// SPDX-License-Identifier: GPL-3.0-or-later

//! Screenshots for the user manual (`docs/manual/`).
//!
//! Synthesizes a three-song set by an 18-piece band input list, writes the
//! first two songs as a real recording folder (two takes, a splice,
//! markers), then runs the real app on the Fake device, whose inputs play
//! the third song. The app records it live and the script takes
//! screenshots of each scene as PPM files.
//!
//! ```sh
//! cargo run --release -p osmt-app --example manual_shots -- <work dir> <image dir>
//! cargo run --release -p osmt-app --example manual_shots -- <work dir> <image dir> readme
//! ```
//!
//! With `readme`, the same band plays a fuller show for the README: a
//! setlist with Go and pacing, pre-roll, auto-markers, a backup copy, a
//! click and a backing track on play tracks, and playback trims
//! (`assets/screenshots/make_readme_images.py` crops the shots).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::f64::consts::TAU;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use eframe::egui;
use osmt_app::controller::AddMedia;
use osmt_app::settings::Settings;
use osmt_app::{Controller, OsmtApp};
use osmt_core::{
    naming, rfc3339_utc, Anchor, ClickSettings, ClickSound, RecordingFolder, Session, ShowConfig,
    TrackMode,
};
use osmt_engine::{ChannelChoice, Device, FakeConfig, FakeSignal, FakeSpeed};
use osmt_wav::{Bext, SampleFormat, WavSpec, WavWriter, WriterOptions};

const RATE: f64 = 48_000.0;

const TRACKS: [(&str, &str); 18] = [
    ("Kick In", "#E5484D"),
    ("Kick Out", "#E5484D"),
    ("Snare Top", "#F76B15"),
    ("Snare Bot", "#F76B15"),
    ("Hi-Hat", "#FFC53D"),
    ("Tom 1", "#FFC53D"),
    ("Tom 2", "#FFC53D"),
    ("Floor Tom", "#FFC53D"),
    ("OH L", "#8D8D8D"),
    ("OH R", "#8D8D8D"),
    ("Bass DI", "#8E4EC6"),
    ("Gtr 1", "#30A46C"),
    ("Gtr 2", "#30A46C"),
    ("Keys L", "#3E63DD"),
    ("Keys R", "#3E63DD"),
    ("Lead Vox", "#D6409F"),
    ("BV 1", "#E93D82"),
    ("BV 2", "#E93D82"),
];

/// (start s, end s, bpm, energy, name)
const SONGS: [(f64, f64, f64, f64, &str); 3] = [
    (18.0, 96.0, 128.0, 1.0, "Opener"),
    (106.0, 176.0, 74.0, 0.55, "Ballad"),
    (186.0, 270.0, 142.0, 1.0, "Closer"),
];
const TOTAL_S: f64 = 280.0;
const TAKE2_AT: f64 = 101.0;
const LIVE_AT: f64 = 181.0;

// ---------------------------------------------------------------- synthesis

struct Rng(u64);
impl Rng {
    fn f(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

struct Ctx {
    energy: f64,
    beat: f64,
    bar: u64,
    chorus: bool,
    fill: bool,
    ballad: bool,
    fade: f64,
    root: f64,
}

const PROG: [f64; 4] = [0.0, 8.0, 3.0, 10.0]; // A F C G, semitones above A

fn ctx(t: f64) -> Option<Ctx> {
    let (s, e, bpm, energy, name) = SONGS.iter().copied().find(|s| t >= s.0 && t < s.1)?;
    let local = t - s;
    let beat = local * bpm / 60.0;
    let bar = (beat / 4.0) as u64;
    let phrase = bar.saturating_sub(4) % 16;
    let chorus = bar >= 4 && phrase >= 8;
    let fade = (local / 0.3).min(1.0) * ((e - t) / 1.5).clamp(0.0, 1.0);
    Some(Ctx {
        energy: energy
            * if bar < 4 {
                0.6
            } else if chorus {
                1.0
            } else {
                0.72
            },
        beat,
        bar,
        chorus,
        fill: phrase % 8 == 7,
        ballad: name == "Ballad",
        fade,
        root: 55.0 * 2f64.powf(PROG[(bar / 2 % 4) as usize] / 12.0),
    })
}

/// Time since the last grid hit at `step` beats (offset `off`), if within the bar pattern.
fn since(beat: f64, step: f64, off: f64, bpm_beats_per_s: f64) -> f64 {
    let x = beat - off;
    if x < 0.0 {
        return 99.0;
    }
    (x % step) / bpm_beats_per_s
}

fn harm(f: f64, t: f64, n: usize, bright: f64) -> f64 {
    (1..=n)
        .map(|k| (TAU * f * k as f64 * t).sin() * bright.powi(k as i32 - 1) / k as f64)
        .sum()
}

/// One sample of every track at time `t`.
fn frame(t: f64, rng: &mut Rng, lp: &mut [f64; 4]) -> [f64; 18] {
    let mut o = [0.0f64; 18];
    let n1 = rng.f();
    let n2 = rng.f();
    // Hiss on every channel.
    for (i, v) in o.iter_mut().enumerate() {
        *v = n1 * 0.0015 * (1.0 + i as f64 * 0.05);
    }
    // Crowd between songs.
    let crowd_env = SONGS
        .iter()
        .map(|s| {
            let a = t - s.1;
            if (0.0..10.0).contains(&a) {
                (a / 0.8).min(1.0) * (1.0 - a / 10.0)
            } else {
                0.0
            }
        })
        .sum::<f64>();
    lp[0] += 0.08 * (n2 - lp[0]);
    let crowd = lp[0] * crowd_env * 1.6;
    o[8] += crowd;
    o[9] += crowd * 0.9;
    o[15] += crowd * 0.15;

    let Some(c) = ctx(t) else {
        // Talk on the lead vocal between songs.
        let s = (t * 4.3).fract();
        if crowd_env > 0.2 && s < 0.6 && (t * 0.9).fract() < 0.7 {
            o[15] += harm(150.0 + 20.0 * (t * 3.1).sin(), t, 6, 0.6) * 0.18 * (s * 6.0).sin().abs();
        }
        return o;
    };
    let bps = SONGS.iter().find(|s| t >= s.0 && t < s.1).unwrap().2 / 60.0;
    let e = c.energy * c.fade;
    let in_bar = c.beat % 4.0;

    // Drums (no drums in the ballad's first 8 bars).
    let drums = !(c.ballad && c.bar < 8);
    let mut kick = 0.0;
    let mut snare = 0.0;
    if drums {
        let kpat = if c.chorus { 1.0 } else { 2.0 };
        let dk = since(c.beat, kpat, 0.0, bps);
        let dk = if !c.chorus && (1.0..2.0).contains(&in_bar) {
            99.0
        } else {
            dk
        };
        let ph = 50.0 * dk + 2.0 * (1.0 - (-40.0 * dk).exp());
        kick = (TAU * ph).sin() * (-dk * 22.0).exp() * e;
        o[0] += kick * 0.9 + n1 * (-dk * 200.0).exp() * 0.2 * e;
        o[1] += (TAU * ph * 0.95).sin() * (-dk * 12.0).exp() * e * 0.7;
        let ds = since(c.beat, 2.0, 1.0, bps);
        let ds = if c.ballad {
            since(c.beat, 4.0, 2.0, bps)
        } else {
            ds
        };
        snare = (n2 * 0.6 + (TAU * 190.0 * ds).sin() * 0.5) * (-ds * 16.0).exp() * e;
        let ghost = if c.chorus {
            n2 * (-since(c.beat, 1.0, 0.75, bps) * 40.0).exp() * 0.12 * e
        } else {
            0.0
        };
        o[2] += snare * 0.85 + ghost;
        o[3] += n1 * (-ds * 20.0).exp() * 0.55 * e;
        let hstep = if c.ballad { 1.0 } else { 0.5 };
        let dh = since(c.beat, hstep, 0.0, bps);
        let open = c.chorus && (in_bar - 3.5).abs() < 0.25;
        let accent = if ((c.beat * 2.0) as u64).is_multiple_of(2) {
            1.0
        } else {
            0.55
        };
        let hat = (n1 - lp[1])
            * (-dh * if open { 6.0 } else { 70.0 }).exp()
            * if open { 0.16 } else { 0.11 * accent }
            * e;
        lp[1] += 0.5 * (n1 - lp[1]);
        o[4] += hat;
        if c.fill && in_bar >= 2.0 {
            let d16 = since(c.beat, 0.25, 0.0, bps);
            let which = ((in_bar - 2.0) / 0.67) as usize;
            let f = [180.0, 135.0, 95.0][which.min(2)];
            let tom = (TAU * f * d16).sin() * (-d16 * 10.0).exp() * 0.8 * e;
            o[5 + which.min(2)] += tom;
            o[8] += tom * 0.25;
            o[9] += tom * 0.3;
        }
        let crash = if c.chorus && c.bar % 8 == 0 && in_bar < 4.0 {
            let d = in_bar / bps;
            n2 * (-d * 1.1).exp() * 0.45 * e
        } else {
            0.0
        };
        o[8] += hat * 0.9 + snare * 0.35 + kick * 0.15 + crash;
        o[9] += hat * 0.5 + snare * 0.3 + kick * 0.2 + crash * 0.9;
    }

    // Bass: eighths (whole notes in the ballad).
    let step = if c.ballad { 4.0 } else { 0.5 };
    let db = since(c.beat, step, 0.0, bps);
    let pump = if c.ballad {
        0.35 + 0.65 * (-db * 0.8).exp()
    } else {
        0.2 + 0.8 * (-db * 7.0).exp()
    };
    o[10] += harm(c.root, t, 5, 0.7) * pump * 0.4 * e;

    // Guitars.
    let g = c.root * 2.0;
    if !c.ballad || c.chorus {
        let dg = since(c.beat, if c.chorus { 1.0 } else { 0.5 }, 0.0, bps);
        let env = if c.chorus {
            0.3 + 0.7 * (-dg * 4.0).exp()
        } else {
            (-dg * 18.0).exp() * 0.5
        };
        let chord = harm(g, t, 7, 0.8) + harm(g * 1.4983, t, 7, 0.8) + harm(g * 2.0, t, 5, 0.7);
        o[11] += chord * env * 0.2 * e;
    }
    let arp = [1.0, 1.4983, 2.0, 2.5198][((c.beat * 2.0) as usize) % 4];
    let da = since(c.beat, 0.5, 0.0, bps);
    o[12] += harm(g * 2.0 * arp, t, 4, 0.5) * (-da * 9.0).exp() * 0.22 * e;

    // Keys: pad, louder in the ballad.
    let pad = harm(c.root * 4.0, t, 3, 0.4)
        + harm(c.root * 4.0 * 1.2599, t, 3, 0.4)
        + harm(c.root * 4.0 * 1.4983, t, 3, 0.4);
    let kl = if c.ballad { 0.32 } else { 0.12 };
    o[13] += pad * kl * c.fade * (0.8 + 0.2 * (t * 0.7).sin());
    o[14] += pad * kl * c.fade * (0.8 + 0.2 * (t * 0.7 + 1.5).sin());

    // Vocals: phrases with breaths, syllables, vibrato.
    let sing = c.bar >= 4 && !(c.bar % 4 == 3 && in_bar >= 2.0);
    if sing {
        let syl = (c.beat * 2.0).fract();
        let env = (syl * 12.0).min(1.0) * (1.0 - syl * 0.55);
        let note = [0.0, 3.0, 5.0, 7.0, 5.0, 3.0, 0.0, -2.0][(c.beat as usize) % 8];
        let f0 = c.root * 4.0 * 2f64.powf(note / 12.0) * (1.0 + 0.006 * (TAU * 5.5 * t).sin());
        let vowel = 0.55 + 0.3 * (c.beat * 1.7).sin();
        let lead = harm(f0, t, 8, vowel) * env * if c.chorus { 0.5 } else { 0.38 };
        o[15] += lead * c.fade + kick * 0.04 + snare * 0.05;
        if c.chorus {
            o[16] += harm(f0 * 1.2599, t, 6, vowel) * env * 0.28 * c.fade + snare * 0.04;
            o[17] += harm(f0 * 1.4983, t, 6, vowel) * env * 0.25 * c.fade + snare * 0.04;
        }
    }
    o
}

fn synth() -> Vec<Vec<f32>> {
    let n = (TOTAL_S * RATE) as usize;
    let mut out: Vec<Vec<f32>> = (0..18).map(|_| Vec::with_capacity(n)).collect();
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mut lp = [0.0; 4];
    for i in 0..n {
        let f = frame(i as f64 / RATE, &mut rng, &mut lp);
        for (k, v) in f.iter().enumerate() {
            out[k].push(v.tanh() as f32 * 0.95);
        }
    }
    out
}

// ------------------------------------------------------- recording folder

fn show() -> ShowConfig {
    let mut s = ShowConfig::new("Riverside Hall - The Lanterns", 18).unwrap();
    let names: Vec<&str> = TRACKS.iter().map(|t| t.0).collect();
    s.rename_from_list(&names.join("\n"));
    for (i, (_, color)) in TRACKS.iter().enumerate() {
        s.set_color(&[i as u32 + 1], Some(color)).unwrap();
    }
    s.arm_all(None);
    s
}

/// `songs`: the Opener and Ballad markers are the setlist's song starts
/// (the README scenario's setlist has songs 1 to 4), for per-song bounces.
fn write_takes(root: &Path, audio: &[Vec<f32>], songs: bool) -> PathBuf {
    let rec = root.join("Riverside Hall 2026-12-05");
    let _ = std::fs::remove_dir_all(&rec);
    let folder = RecordingFolder::create(&rec).unwrap();
    let device = osmt_core::DeviceInfo {
        host: "Fake".into(),
        name: "Fake Device".into(),
        channels: 32,
    };
    let mut session = Session::new(show(), Some(device));
    let ids: Vec<u32> = (1..=18).collect();
    for (k, (a, b)) in [(0.0, TAKE2_AT), (TAKE2_AT, LIVE_AT)]
        .into_iter()
        .enumerate()
    {
        let alloc = folder.allocate_take(&session, &ids).unwrap();
        let (s0, s1) = ((a * RATE) as usize, (b * RATE) as usize);
        for f in &alloc.files {
            let name = &session.show.track(f.track_id).unwrap().name;
            let mut w = WavWriter::create_new(
                alloc.path_of(f),
                WavSpec {
                    sample_rate: RATE as u32,
                    format: SampleFormat::Pcm24,
                },
                &Bext::new(
                    naming::bext_description(name, alloc.number),
                    s0 as u64,
                    SystemTime::now(),
                ),
                WriterOptions::default(),
            )
            .unwrap();
            w.write_samples(&audio[f.track_id as usize - 1][s0..s1])
                .unwrap();
            w.finish().unwrap();
        }
        let mut take = alloc.into_take(rfc3339_utc(SystemTime::now()), s0 as u64, k > 0);
        take.length_samples = (s1 - s0) as u64;
        session.add_take(take);
    }
    session
        .add_marker(1, (SONGS[0].0 * RATE) as u64, "Opener")
        .unwrap();
    session
        .add_marker(2, ((SONGS[1].0 - TAKE2_AT) * RATE) as u64, "Ballad")
        .unwrap();
    if songs {
        for (m, song) in session.markers.iter_mut().zip([1, 2]) {
            m.kind = Some(osmt_core::MarkerKind::SongStart);
            m.song = Some(song);
        }
    }
    folder.save_session(&session).unwrap();
    rec
}

// ------------------------------------------------------------ the script

struct Shots {
    app: OsmtApp,
    out: PathBuf,
    rec: PathBuf,
    step: usize,
    since: Instant,
    /// Set by the screenshot callback once the image is saved.
    waiting: Option<Arc<AtomicBool>>,
    marked: bool,
    /// The README scenario's bounce has started.
    bounced: bool,
    /// The README scenario instead of the manual's.
    readme: bool,
}

fn save_ppm(path: &Path, img: &egui::ColorImage) {
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    write!(f, "P6\n{} {}\n255\n", img.size[0], img.size[1]).unwrap();
    for p in &img.pixels {
        f.write_all(&[p.r(), p.g(), p.b()]).unwrap();
    }
}

impl Shots {
    fn elapsed(&self) -> f64 {
        self.since.elapsed().as_secs_f64()
    }

    fn next(&mut self) {
        self.step += 1;
        self.since = Instant::now();
    }

    fn shoot(&mut self, ctx: &egui::Context, name: &'static str) {
        let done = Arc::new(AtomicBool::new(false));
        self.waiting = Some(Arc::clone(&done));
        let path = self.out.join(format!("{name}.ppm"));
        ctx.request_screenshot(move |img| {
            save_ppm(&path, &img);
            eprintln!("saved {name} ({}x{})", img.size[0], img.size[1]);
            done.store(true, Ordering::Release);
        });
    }

    fn fit(&mut self, seconds: f64) {
        let w = self.app.lanes_width();
        self.app.view.fit((seconds * RATE) as u64, w);
    }

    fn script(&mut self, ctx: &egui::Context) {
        match &self.waiting {
            Some(done) if !done.load(Ordering::Acquire) => return,
            Some(_) => {
                // Saving takes a moment: the next step's time starts now.
                self.waiting = None;
                self.since = Instant::now();
            }
            None => {}
        }
        if self.readme {
            self.readme_script(ctx);
            return;
        }
        let t = self.elapsed();
        match self.step {
            // Waveforms of takes 1 and 2 loaded.
            0 => {
                if t > 1.0 && (self.app.ctl.waves().len() >= 36 || t > 30.0) {
                    self.app.follow = false;
                    self.next();
                }
            }
            1 => {
                self.app.ctl.record().unwrap();
                self.next();
            }
            // Record the third song; drop a marker as it starts.
            2 => {
                self.fit(262.0);
                if t > 5.0 && !self.marked {
                    self.marked = true;
                    self.app.ctl.add_marker().unwrap();
                }
                if t > 46.0 {
                    self.shoot(ctx, "hero");
                    self.next();
                }
            }
            3 => {
                self.app.main_view = osmt_app::app::View::MeterBridge;
                if t > 1.5 {
                    self.shoot(ctx, "meter-bridge");
                    self.next();
                }
            }
            4 => {
                self.app.main_view = osmt_app::app::View::Lanes;
                self.app.ctl.stop_recording().unwrap();
                self.next();
            }
            // The recorder's final session arrives after the stop; rename
            // the take and marker names once it is in.
            5 => {
                if t < 2.0 {
                    return;
                }
                let ctl = &mut self.app.ctl;
                let ids: Vec<u32> = ctl
                    .session()
                    .unwrap()
                    .markers
                    .iter()
                    .map(|m| m.id)
                    .collect();
                if let Some(&id) = ids.get(2) {
                    ctl.rename_marker(id, "Closer").unwrap();
                }
                for (take, name) in [(1, "Opener"), (2, "Ballad"), (3, "Closer")] {
                    ctl.rename_take(take, name).unwrap();
                }
                self.next();
            }
            // Virtual soundcheck: loop the ballad.
            6 => {
                let ctl = &mut self.app.ctl;
                ctl.select_section_at((140.0 * RATE) as u64);
                ctl.toggle_loop();
                ctl.seek((150.0 * RATE) as u64);
                ctl.play().unwrap();
                self.next();
            }
            7 => {
                let len = self.app.ctl.timeline_length() as f64 / RATE;
                self.fit(len);
                if t > 5.0 {
                    self.shoot(ctx, "soundcheck");
                    self.next();
                }
            }
            8 => {
                self.app.ctl.pause();
                self.app.show_editor = true;
                if t > 1.0 {
                    self.shoot(ctx, "show-editor");
                    self.next();
                }
            }
            9 => {
                self.app.show_editor = false;
                self.app.about = true;
                if t > 1.0 {
                    self.shoot(ctx, "about");
                    self.next();
                }
            }
            // Options → Remote control, with a made-up network address.
            10 => {
                self.app.about = false;
                if t < 0.1 {
                    let ctl = &mut self.app.ctl;
                    ctl.set_remote_bind(IpAddr::V4(Ipv4Addr::LOCALHOST));
                    ctl.edit_remote(|r| {
                        r.enabled = true;
                        r.pin = Some("0427".into());
                    })
                    .unwrap();
                    self.app.remote.fixed_addresses = Some(vec![
                        Ipv4Addr::new(192, 168, 1, 20),
                        Ipv4Addr::new(10, 0, 0, 5),
                    ]);
                    self.app.remote.open = true;
                }
                if t > 1.5 {
                    self.shoot(ctx, "remote");
                    self.next();
                }
            }
            11 => {
                self.app.remote.open = false;
                if t < 0.1 {
                    self.app.ctl.set_remote_enabled(false);
                    self.app.open_export_selection();
                }
                if t > 1.0 {
                    self.shoot(ctx, "export-selection");
                    self.next();
                }
            }
            12 => {
                if t < 0.1 {
                    self.app.open_export_sections();
                }
                if t > 1.0 {
                    self.shoot(ctx, "export-sections");
                    self.next();
                }
            }
            _ => {
                eprintln!("done: {}", self.rec.display());
                std::process::exit(0);
            }
        }
    }
}

// ------------------------------------------------------- README scenario

/// Play tracks added for the README: 19 Click, 20 a backing track.
const CLICK: u32 = 19;
const STEM: u32 = 20;

/// Turns the opened recording's show into a fuller one: a setlist with
/// targets and tempos, a click and a keys stem on play tracks (top lanes),
/// a base mix, a send level on the stem, section mixes with a mix on the
/// Ballad, pre-roll, auto-markers and a backup copy.
fn readme_setup(ctl: &mut Controller, work: &Path, audio: &[Vec<f32>]) {
    ctl.edit_show(|s| {
        s.set_track_count(20).unwrap();
        s.rename(CLICK, "Click").unwrap();
        s.rename(STEM, "Keys Stem").unwrap();
        s.set_color(&[CLICK], Some("#8D8D8D")).unwrap();
        s.set_color(&[STEM], Some("#12A594")).unwrap();
        s.set_mix_level(&[1, 2], -4.0).unwrap();
        s.set_mix_level(&[4], -8.5).unwrap();
        s.set_mix_invert(&[4], true).unwrap();
        s.set_pan(&[5], -0.4).unwrap();
        s.set_pan(&[6], 0.4).unwrap();
        s.set_mix_level(&[16], -12.0).unwrap();
        s.move_lanes(&[CLICK, STEM], Some(1)).unwrap();
    });
    for id in [CLICK, STEM] {
        ctl.set_track_mode(id, TrackMode::Play).unwrap();
    }
    ctl.set_send(&[STEM], -3.0).unwrap();
    // Channel strips (FR-48), as in SPEC use case 12: Light on the toms
    // and overheads, S-Channel with the Lead Vocal preset on the singer.
    let preset = |kind, name: &str| {
        osmt_core::strip_presets::factory_presets(kind)
            .into_iter()
            .find(|p| p.name == name)
            .unwrap()
            .strip
    };
    use osmt_core::StripKind::{Light, SChannel};
    for (ids, strip) in [
        (&[6u32, 7, 8][..], preset(Light, "Toms")),
        (&[9, 10][..], preset(Light, "Overheads")),
        (&[1, 2][..], preset(Light, "Kick")),
        (&[16][..], preset(SChannel, "Lead Vocal")),
    ] {
        for &id in ids {
            ctl.apply_strip_preset(id, &strip).unwrap();
        }
    }
    ctl.edit_setlist(|l| {
        l.paste("Opener\nBallad\nCloser\nEncore");
        for (song, (target, bpm)) in
            l.songs
                .iter_mut()
                .zip([(80, 128.0), (75, 74.0), (85, 142.0), (240, 96.0)])
        {
            song.target_s = Some(target);
            song.bpm = Some(bpm);
        }
    });
    // Section mixes (FR-40): the Ballad pulls the drums down and the
    // vocal up.
    ctl.set_section_mixes(true);
    let ballad = ctl.setlist().unwrap().songs[1].id;
    let show = ctl.show().clone();
    let mut snap = osmt_core::MixSnapshot::of_show(&show).edited(
        &show,
        &[1, 2, 3, 4, 5, 6, 7, 8],
        osmt_core::MixEdit::Move(-6.0),
    );
    snap = snap.edited(&show, &[16], osmt_core::MixEdit::Level(-2.0));
    ctl.set_song_mix(ballad, Some(snap)).unwrap();
    ctl.set_pre_roll(Some(10.0));
    ctl.set_auto_markers_on(true);
    ctl.set_click_settings(Some(ClickSettings {
        track_id: CLICK,
        sound: ClickSound::Woodblock,
        accent: true,
        level_db: -6.0,
    }));
    let backup = work.join("Backup drive");
    std::fs::create_dir_all(&backup).unwrap();
    ctl.set_backup(true, Some(backup)).unwrap();

    // The keys part of the closer as a stem, tied to the Closer's start.
    let show = work.join("The Lanterns Tour.osmt");
    ctl.save_show(Some(&show)).unwrap();
    let stem = work.join("Closer Keys.wav");
    let _ = std::fs::remove_file(&stem);
    let (a, b) = ((SONGS[2].0 * RATE) as usize, (SONGS[2].1 * RATE) as usize);
    let mut w = WavWriter::create_new(
        &stem,
        WavSpec {
            sample_rate: RATE as u32,
            format: SampleFormat::Pcm24,
        },
        &Bext::new("Closer Keys", 0, SystemTime::now()),
        WriterOptions::default(),
    )
    .unwrap();
    let mix: Vec<f32> = (a..b)
        .map(|i| 0.5 * (audio[13][i] + audio[14][i]))
        .collect();
    w.write_samples(&mix).unwrap();
    w.finish().unwrap();
    ctl.add_media(
        &stem,
        AddMedia {
            track_id: STEM,
            anchor: Anchor::Tied {
                song: 3,
                offset_s: 0.0,
            },
            channels: ChannelChoice::MonoMix,
        },
    )
    .unwrap();
    assert!(ctl.wait_media(std::time::Duration::from_secs(60)));
    ctl.save_show(None).unwrap();
}

/// A console read for the grab preview: 20 input channels of a Yamaha
/// TF5, channel 9 not answering.
fn grab_read() -> osmt_console::ConsoleMixRead {
    use osmt_console::{ChannelMix, ConsoleFader};
    let channels = (1..=20u32)
        .map(|ch| {
            let (level_db, pan) = match ch {
                1 | 2 => (-5.5, 0.0),
                3 => (-3.0, 0.0),
                4 => (-9.0, 0.0),
                5 => (-14.0, -0.4),
                6 => (-14.0, 0.4),
                9 | 10 => (-8.0, if ch == 9 { -1.0 } else { 1.0 }),
                11 => (-2.0, 0.0),
                12 => (-6.0, -0.6),
                13 => (-6.0, 0.6),
                16 => (1.5, 0.0),
                17 => (-4.0, -0.25),
                _ => (0.0, 0.0),
            };
            ChannelMix {
                channel: ch,
                mix: (ch != 9).then_some(ConsoleFader {
                    level_db,
                    pan,
                    mute: ch == 18,
                }),
            }
        })
        .collect();
    osmt_console::ConsoleMixRead {
        model: Some("TF5".into()),
        channels,
    }
}

impl Shots {
    fn readme_script(&mut self, ctx: &egui::Context) {
        let t = self.elapsed();
        match self.step {
            0 => {
                if t > 1.0 && (self.app.ctl.waves().len() >= 36 || t > 30.0) {
                    self.app.follow = false;
                    self.next();
                }
            }
            1 => {
                self.app.ctl.record().unwrap();
                self.app.ctl.set_click_on(true).unwrap();
                self.next();
            }
            // The closer starts: Go, with its keys stem and the click at
            // its tempo; a tap run checks the tempo.
            2 => {
                self.fit(262.0);
                if t > 3.0 && !self.marked {
                    self.marked = true;
                    let ctl = &mut self.app.ctl;
                    ctl.pick_next_song(Some(3)).unwrap();
                    ctl.go().unwrap();
                }
                if t > 30.0 && self.app.ctl.tap_count() == 0 {
                    let now = Instant::now();
                    for k in (0..6).rev() {
                        let at = now - std::time::Duration::from_secs_f64(k as f64 * 60.0 / 141.0);
                        self.app.ctl.tap_at(at);
                    }
                }
                if t > 40.0 {
                    self.shoot(ctx, "readme-hero");
                    self.next();
                }
            }
            3 => {
                self.app.setlist.open = true;
                if t > 1.5 {
                    self.shoot(ctx, "readme-setlist");
                    self.next();
                }
            }
            4 => {
                self.app.setlist.open = false;
                self.app.main_view = osmt_app::app::View::MeterBridge;
                if t > 1.5 {
                    self.shoot(ctx, "readme-meters");
                    self.step = 40;
                    self.since = Instant::now();
                }
            }
            // The mixer (FR-38) and the stereo mix (FR-39) on a spare pair
            // of the fake device's outputs, so its master meters move.
            40 => {
                if t < 0.1 {
                    self.app.main_view = osmt_app::app::View::Mixer;
                    self.app
                        .ctl
                        .set_stereo_settings(osmt_app::settings::StereoSettings {
                            main_pair: true,
                            left: 31,
                            ..Default::default()
                        });
                    self.app.ctl.set_stereo_on(true);
                }
                if t > 3.0 {
                    self.shoot(ctx, "readme-mixer");
                    self.next();
                }
            }
            41 => {
                self.app.stereo.open = true;
                if t > 1.5 {
                    self.shoot(ctx, "readme-stereo");
                    self.step = 50;
                    self.since = Instant::now();
                }
            }
            // The strip editor (FR-48) on the singer's S-Channel and on a
            // tom's Light strip, with the stereo mix on so the meters move.
            50 => {
                if t < 0.1 {
                    self.app.stereo.open = false;
                    self.app.open_strip_editor(16);
                }
                if t > 2.5 {
                    self.shoot(ctx, "readme-strip");
                    self.next();
                }
            }
            51 => {
                if t < 0.1 {
                    self.app.open_strip_editor(6);
                }
                if t > 2.5 {
                    self.shoot(ctx, "readme-strip-light");
                    self.next();
                }
            }
            52 => {
                self.app.close_strip_editor();
                self.step = 42;
                self.since = Instant::now();
            }
            // A grab preview (FR-41) from a simulated Yamaha TF read.
            42 => {
                if t < 0.1 {
                    self.app.ctl.set_stereo_on(false);
                    self.app
                        .open_grab_preview(osmt_app::controller::GrabTarget::Base, grab_read());
                }
                if t > 1.5 {
                    self.shoot(ctx, "readme-grab");
                    self.next();
                }
            }
            43 => {
                self.app.close_grab();
                self.next();
            }
            // The Big clock (FR-47), as a window inside the main one so the
            // main window's screenshot holds it.
            44 => {
                if t < 0.1 {
                    ctx.set_embed_viewports(true);
                    self.app.set_big_clock_open(true);
                }
                if t > 2.0 {
                    self.shoot(ctx, "readme-clock");
                    self.next();
                }
            }
            45 => {
                self.app.set_big_clock_open(false);
                ctx.set_embed_viewports(false);
                self.step = 5;
                self.since = Instant::now();
            }
            5 => {
                self.app.main_view = osmt_app::app::View::Lanes;
                self.app.ctl.set_click_on(false).unwrap();
                self.app.ctl.stop_recording().unwrap();
                self.next();
            }
            6 => {
                if t < 2.0 {
                    return;
                }
                let ctl = &mut self.app.ctl;
                for (take, name) in [(1, "Opener"), (2, "Ballad"), (3, "Closer")] {
                    ctl.rename_take(take, name).unwrap();
                }
                self.step = 60;
                self.since = Instant::now();
            }
            // Preflight (FR-45) on the fake device.
            60 => {
                let ctl = &mut self.app.ctl;
                if ctl.preflight_progress().is_none() && ctl.preflight_result().is_none() {
                    ctl.preflight().unwrap();
                    self.app.preflight_win.open = true;
                }
                if self.app.ctl.preflight_result().is_some() && t > 1.5 {
                    self.shoot(ctx, "readme-preflight");
                    self.next();
                }
            }
            // A schedule (FR-46) for tomorrow, so it waits and never arms
            // during the run; the show editor shows its section.
            61 => {
                if self.app.ctl.show().schedule.is_none() {
                    self.app.preflight_win.open = false;
                    let tomorrow = chrono::Local::now().date_naive() + chrono::Days::new(1);
                    let hm = |h, m| chrono::NaiveTime::from_hms_opt(h, m, 0).unwrap();
                    self.app.ctl.edit_show(|s| {
                        s.schedule = Some(osmt_core::Schedule {
                            enabled: true,
                            date: Some(tomorrow),
                            arm_at: hm(19, 30),
                            start: osmt_core::StartMode::Signal,
                            start_at: Some(hm(20, 0)),
                            stop_after_silence_min: Some(10),
                            stop_not_before: Some(hm(22, 30)),
                            start_level_db: None,
                        });
                    });
                    self.app.show_editor = true;
                }
                if t > 1.5 {
                    self.shoot(ctx, "readme-schedule");
                    self.next();
                }
            }
            62 => {
                self.app.show_editor = false;
                self.app.ctl.edit_show(|s| s.schedule = None);
                let ctl = &mut self.app.ctl;
                ctl.select_section_at((140.0 * RATE) as u64);
                ctl.toggle_loop();
                ctl.seek((150.0 * RATE) as u64);
                ctl.play().unwrap();
                self.step = 7;
                self.since = Instant::now();
            }
            7 => {
                let len = self.app.ctl.timeline_length() as f64 / RATE;
                self.fit(len);
                if t > 5.0 {
                    self.shoot(ctx, "readme-soundcheck");
                    self.next();
                }
            }
            8 => {
                if t < 0.1 {
                    self.app.ctl.pause();
                    self.app.open_export_daw();
                }
                if t > 1.0 {
                    self.shoot(ctx, "readme-export-daw");
                    self.next();
                }
            }
            // Bounce mix (FR-42): one MP3 per song.
            9 => {
                if t < 0.1 {
                    self.app.close_dialog();
                    self.app.open_bounce(osmt_core::BounceRange::Songs);
                }
                if t > 1.0 {
                    self.shoot(ctx, "readme-bounce");
                    self.next();
                }
            }
            // Share on (FR-43) with a made-up network address, then the
            // bounce; its results window shows the share QR code.
            10 => {
                if t < 0.1 {
                    self.app.close_bounce();
                    let ctl = &mut self.app.ctl;
                    ctl.set_remote_bind(IpAddr::V4(Ipv4Addr::LOCALHOST));
                    ctl.edit_remote(|r| {
                        r.share = true;
                        r.share_code = Some("K7M2QX".into());
                    })
                    .unwrap();
                    self.app.remote.fixed_addresses = Some(vec![
                        Ipv4Addr::new(192, 168, 1, 20),
                        Ipv4Addr::new(10, 0, 0, 5),
                    ]);
                }
                if !self.bounced {
                    self.bounced = true;
                    self.app
                        .ctl
                        .start_bounce(osmt_core::BounceRange::Songs)
                        .unwrap();
                }
                if self.app.bounce_done_open() {
                    self.next();
                }
            }
            // The results window has faded in.
            11 => {
                if t > 1.5 {
                    self.shoot(ctx, "readme-bounce-done");
                    self.next();
                }
            }
            12 => {
                if t < 0.1 {
                    self.app.close_bounce();
                    ctx.memory_mut(|m| m.reset_areas());
                    self.app.remote.open = true;
                }
                if t > 1.5 {
                    self.shoot(ctx, "readme-share");
                    self.next();
                }
            }
            _ => {
                eprintln!("done: {}", self.rec.display());
                std::process::exit(0);
            }
        }
    }
}

impl eframe::App for Shots {
    /// The real mouse pointer is ignored, so no tooltip or hover shows
    /// in the shots.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        raw_input.events.retain(|e| {
            !matches!(
                e,
                egui::Event::PointerMoved(_)
                    | egui::Event::MouseMoved(_)
                    | egui::Event::PointerButton { .. }
                    | egui::Event::MouseWheel { .. }
            )
        });
        raw_input.events.push(egui::Event::PointerGone);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.draw(ui);
        self.script(ui.ctx());
        ui.ctx().request_repaint();
    }
}

fn main() -> eframe::Result {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let (work, out) = (args[0].clone(), args[1].clone());
    let readme = args.get(2).is_some_and(|a| a.as_os_str() == "readme");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&out).unwrap();

    eprintln!("synthesizing…");
    let audio = synth();
    let rec = write_takes(&work, &audio, readme);
    let live: Vec<Vec<f32>> = audio
        .iter()
        .map(|a| a[(LIVE_AT * RATE) as usize..].to_vec())
        .collect();
    let device = Device::fake(FakeConfig {
        name: "Fake Device".into(),
        channels: 32,
        buffer_frames: 256,
        signal: FakeSignal::Clips(Arc::new(live)),
        speed: FakeSpeed::RealTime,
        ..FakeConfig::default()
    });
    let mut ctl = Controller::with_device(Settings::default(), device).unwrap();
    ctl.open_folder(&rec).unwrap();
    if readme {
        readme_setup(&mut ctl, &work, &audio);
    }
    drop(audio);
    let app = OsmtApp::new(ctl);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(osmt_app::DISPLAY_NAME)
            .with_inner_size([1600.0, 1000.0])
            .with_resizable(false),
        ..Default::default()
    };
    eframe::run_native(
        osmt_app::DISPLAY_NAME,
        options,
        Box::new(move |_cc| {
            Ok(Box::new(Shots {
                app,
                out,
                rec,
                step: 0,
                since: Instant::now(),
                waiting: None,
                marked: false,
                bounced: false,
                readme,
            }))
        }),
    )
}
