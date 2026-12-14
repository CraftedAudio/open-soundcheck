// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 36 acceptance tests: bouncing the stereo mix (FR-42, NFR-13)
//! from recordings made on the fake device.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use osmt_core::bounce::MAX_TRUE_PEAK_DBTP;
use osmt_core::strip_presets::factory_presets;
use osmt_core::{
    mix_level_gain, BounceFormat, BounceRange, BounceSettings, ClickSettings, MarkerKind,
    MarkerSource, MixSnapshot, NewMarker, RecordingFolder, Session, Setlist, ShowConfig, StripKind,
    TakeFile, TrackMix, TrackMode,
};
use osmt_engine::*;
use osmt_wav::{pcm24_to_f32, Bext, SampleFormat, WavReader, WavSpec, WavWriter, WriterOptions};

// Debug builds only: assert_no_alloc compiles the checker out of release.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block
const RATE: u64 = 48_000;
/// One 24-bit step.
const LSB: f32 = 1.0 / 8_388_608.0;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-bounce-{name}-{}-{}",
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

/// Three record tracks (sines at 100, 200, 300 Hz) and, with `click`, a
/// fourth, play track holding the click: 2 s, a splice, 2 s.
fn record(dir: &TestDir, click: bool) -> (RecordingFolder, Session) {
    record_at(dir, click, RATE as u32)
}

fn record_at(dir: &TestDir, click: bool, rate: u32) -> (RecordingFolder, Session) {
    let n = if click { 4 } else { 3 };
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let mut show = ShowConfig::new("Tour", n).unwrap();
    show.sample_rate = rate;
    if click {
        show.set_mode(4, TrackMode::Play).unwrap();
        show.click = Some(ClickSettings::new(4));
    }
    show.arm_all(None);
    let dev = Device::fake(FakeConfig {
        channels: 4,
        sample_rate: rate,
        buffer_frames: B as u32,
        signal: FakeSignal::Sine { amplitude: 0.3 },
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    });
    let mut rec =
        Recorder::open(&dev, &InputConfig::default(), RecorderOptions::default()).unwrap();
    rec.record(folder.clone(), Session::new(show, None))
        .unwrap();
    // 2 s, a splice, 2 s.
    let blocks = 2 * rate as usize / B;
    rec.input_mut().step(blocks).unwrap();
    rec.splice().unwrap();
    rec.input_mut().step(blocks).unwrap();
    let s = rec.stop().unwrap();
    assert_eq!(s.takes.len(), 2);
    assert_eq!(s.timeline_length(), 4 * u64::from(rate));
    (folder, s)
}

/// Mix levels and pans, lane M/S that a bounce must ignore, a master
/// level, and (with `section`) a section mix from 3 s.
fn mix(s: &mut Session, section: bool) -> Option<(u64, MixSnapshot)> {
    let show = &mut s.show;
    show.set_mix_level(&[1], -6.0).unwrap();
    show.set_pan(&[1], -0.5).unwrap();
    show.set_mix_invert(&[2], true).unwrap();
    show.set_pan(&[2], 0.3).unwrap();
    show.set_mix_level(&[3], 2.0).unwrap();
    show.set_pan(&[3], 1.0).unwrap();
    show.set_master_db(-3.0);
    // Listening switches only.
    show.set_solo(1, true).unwrap();
    show.set_muted(2, true).unwrap();
    if !section {
        return None;
    }
    show.section_mixes = true;
    let mut snap = MixSnapshot::default();
    snap.set(
        1,
        TrackMix {
            level_db: 0.0,
            pan: 0.2,
            ..TrackMix::default()
        },
    );
    snap.set(
        2,
        TrackMix {
            mute: true,
            ..TrackMix::default()
        },
    );
    let take2 = s.takes[1].id;
    let id = s.add_marker(take2, RATE, "Chorus").unwrap();
    assert!(s.set_marker_mix(id, Some(snap.clone())));
    Some((
        3 * RATE,
        s.markers.iter().find(|m| m.id == id)?.mix.clone()?,
    ))
}

/// One track's samples over the whole timeline (silence where it has no
/// file), from its take files.
fn track_signal(folder: &RecordingFolder, s: &Session, id: u32) -> Vec<f32> {
    let mut v = vec![0.0; s.timeline_length() as usize];
    for t in &s.takes {
        for f in t.files.iter().filter(|f| f.track_id == id) {
            let mut r = WavReader::open(folder.root().join(&t.folder).join(&f.file)).unwrap();
            let mut buf = vec![0.0; r.info().num_samples as usize];
            r.read_f32(&mut buf).unwrap();
            let at = t.start_sample as usize;
            v[at..at + buf.len()].copy_from_slice(&buf);
        }
    }
    v
}

/// The stereo mix computed independently: each track (`(id, shift)`) ×
/// its mix gains, ramped over 10 ms into the section mix, × master.
fn expected(
    folder: &RecordingFolder,
    s: &Session,
    tracks: &[(u32, usize)],
    section: Option<&(u64, MixSnapshot)>,
) -> Vec<f32> {
    let len = s.timeline_length() as usize;
    let ramp = (0.01 * RATE as f64) as usize;
    let master = mix_level_gain(s.show.stereo_mix().master_db);
    let mut out = vec![0.0f32; 2 * len];
    for &(id, shift) in tracks {
        let sig = track_signal(folder, s, id);
        let t = s.show.track(id).unwrap();
        let (l0, r0) = t.mix.gains();
        for (p, o) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let Some(&x) = p.checked_sub(shift).and_then(|q| sig.get(q)) else {
                continue;
            };
            let (gl, gr) = match section {
                Some((at, snap)) if p as u64 >= *at => {
                    let (l1, r1) = snap.mix_for(t).gains();
                    let k = (p as u64 - at + 1) as f32 / ramp as f32;
                    if k < 1.0 {
                        (l0 + (l1 - l0) * k, r0 + (r1 - r0) * k)
                    } else {
                        (l1, r1)
                    }
                }
                _ => (l0, r0),
            };
            o[0] += x * gl;
            o[1] += x * gr;
        }
    }
    for v in &mut out {
        *v *= master;
    }
    out
}

fn settings(range: BounceRange, format: BounceFormat, normalize: Option<f64>) -> BounceSettings {
    BounceSettings {
        range,
        format,
        mp3_kbps: 256,
        normalize,
        include_click: false,
        strips: true,
    }
}

fn run(folder: &RecordingFolder, s: &Session, st: BounceSettings) -> Result<BounceResult> {
    let cancel = AtomicBool::new(false);
    bounce(folder, s, st, None, &cancel, |_, _, _| {}, |_| {})
}

/// A 24-bit stereo WAV's samples.
fn read_stereo(path: &Path) -> Vec<f32> {
    let mut r = hound::WavReader::open(path).unwrap();
    assert_eq!(r.spec().channels, 2);
    assert_eq!(r.spec().bits_per_sample, 24);
    r.samples::<i32>()
        .map(|s| pcm24_to_f32(s.unwrap()))
        .collect()
}

/// The BWF time reference of a WAV.
fn time_reference(path: &Path) -> u64 {
    let b = std::fs::read(path).unwrap();
    let at = b.windows(4).position(|w| w == b"bext").unwrap() + 8 + 338;
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn assert_close(got: &[f32], want: &[f32], tol: f32) {
    assert_eq!(got.len(), want.len(), "length");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert!(
            (g - w).abs() <= tol,
            "sample {i} (frame {}): {g} vs {w}",
            i / 2
        );
    }
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut m = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            m.extend(snapshot(&p));
        } else {
            m.insert(p.clone(), std::fs::read(&p).unwrap());
        }
    }
    m
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Loudness and true peak measured from a file.
fn measure(frames: &[f32]) -> (f64, f64) {
    let mut m =
        ebur128::EbuR128::new(2, RATE as u32, ebur128::Mode::I | ebur128::Mode::TRUE_PEAK).unwrap();
    m.add_frames_f32(frames).unwrap();
    let tp = m.true_peak(0).unwrap().max(m.true_peak(1).unwrap());
    (m.loudness_global().unwrap(), 20.0 * tp.log10())
}

#[test]
fn a_bounce_is_the_mix_sample_exact_across_splices_and_sections() {
    let dir = TestDir::new("exact");
    let (folder, mut s) = record(&dir, false);
    let section = mix(&mut s, true);
    let audio = snapshot(&folder.root().join("Audio"));

    let r = run(
        &folder,
        &s,
        settings(BounceRange::Whole, BounceFormat::Wav, None),
    )
    .unwrap();
    assert!(r.dir.starts_with(folder.exports_dir()));
    assert!(r
        .dir
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("Mix "));
    assert_eq!(r.files.len(), 1);
    let f = &r.files[0];
    let date = s.local_date().unwrap();
    assert_eq!(f.title, format!("Tour {date}"));
    assert_eq!(
        f.path.file_name().unwrap().to_string_lossy(),
        format!("Tour {date}.wav")
    );
    assert_eq!(f.frames, 4 * RATE);
    assert_eq!(f.gain_db, None);
    assert_eq!(f.limited_frames, 0);

    let got = read_stereo(&f.path);
    let want = expected(&folder, &s, &[(1, 0), (2, 0), (3, 0)], section.as_ref());
    // Rounded to 24 bits; float order may differ in the last step.
    assert_close(&got, &want, 1.5 * LSB);
    // The section switch is really there: track 2 goes silent.
    assert_ne!(got[2 * 100_000], got[2 * 190_000]);
    assert_eq!(time_reference(&f.path), 0);

    // Sources are untouched; nothing but the bounce folder was written.
    assert_eq!(snapshot(&folder.root().join("Audio")), audio);
    assert_eq!(names(&folder.exports_dir()).len(), 1);
    assert!(!names(&r.dir).iter().any(|n| n.ends_with(".part")));
}

/// Light on track 1, S-Channel on track 3; track 2 stays without.
fn strips(s: &mut Session) {
    for (id, kind, preset) in [(1, StripKind::Light, 5), (3, StripKind::SChannel, 4)] {
        let strip = factory_presets(kind)[preset].strip.clone();
        s.show.set_strip(&[id], Some(strip)).unwrap();
    }
}

#[test]
fn a_bounce_runs_the_strips_and_stays_on_its_samples() {
    let dir = TestDir::new("strips");
    let (folder, mut s) = record(&dir, false);
    let section = mix(&mut s, true).unwrap();
    let dry = expected(&folder, &s, &[(1, 0), (2, 0), (3, 0)], Some(&section));
    strips(&mut s);
    let bounce_of = |s: &Session, range, strips| {
        let st = BounceSettings {
            strips,
            ..settings(range, BounceFormat::Wav, None)
        };
        run(&folder, s, st).unwrap().files
    };

    // Each strip run offline on its track, its latency taken back, then
    // gains, the section switch on its sample and the sum.
    let len = s.timeline_length() as usize;
    let ramp = (0.01 * RATE as f64) as f32;
    let mut want = vec![0.0f32; 2 * len];
    for id in 1..=3 {
        let t = s.show.track(id).unwrap();
        let mut sig = track_signal(&folder, &s, id);
        if let Some(strip) = t.mix.running_strip() {
            let mut p = StripProcessor::new(strip, RATE as u32);
            let late = p.latency();
            sig.resize(len + late, 0.0);
            sig = sig.iter().map(|&x| p.process(x)).skip(late).collect();
        }
        let (l0, r0) = t.mix.gains();
        let (l1, r1) = section.1.mix_for(t).gains();
        for (f, o) in want.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let k = ((f as f32 + 1.0 - section.0 as f32) / ramp).clamp(0.0, 1.0);
            o[0] += sig[f] * (l0 + (l1 - l0) * k);
            o[1] += sig[f] * (r0 + (r1 - r0) * k);
        }
    }
    let master = mix_level_gain(s.show.stereo_mix().master_db);
    want.iter_mut().for_each(|v| *v *= master);
    let whole = bounce_of(&s, BounceRange::Whole, true);
    let got = read_stereo(&whole[0].path);
    assert_close(&got, &want, 1.5 * LSB);
    assert!(got.iter().zip(&dry).any(|(g, d)| (g - d).abs() > 0.01));

    // Without the strips, and with every strip off: as before.
    let without = bounce_of(&s, BounceRange::Whole, false);
    assert_close(&read_stereo(&without[0].path), &dry, 1.5 * LSB);
    let mut off = s.clone();
    for id in [1, 3] {
        let mut strip = off.show.track(id).unwrap().mix.strip.clone().unwrap();
        strip.set_on(false);
        off.show.set_strip(&[id], Some(strip)).unwrap();
    }
    let off = bounce_of(&off, BounceRange::Whole, true);
    assert_close(&read_stereo(&off[0].path), &dry, 1.5 * LSB);

    // Sections one after the other are the whole, cut at their markers.
    let take = s.takes[0].id;
    s.add_marker(take, 0, "Verse").unwrap();
    s.add_marker(take, 50_001, "Bridge").unwrap();
    let parts = bounce_of(&s, BounceRange::Sections, true);
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0].frames, 50_001);
    let joined: Vec<f32> = parts.iter().flat_map(|f| read_stereo(&f.path)).collect();
    assert_close(&joined, &got, 1.5 * LSB);

    // A selection from the middle: its strips have settled (here they
    // start at 0, less than 5 s before), and it starts on its sample.
    let (start, end) = (100_003, 150_000);
    let cut = bounce_of(&s, BounceRange::Selection { start, end }, true);
    let range = 2 * start as usize..2 * end as usize;
    assert_close(&read_stereo(&cut[0].path), &got[range], 1.5 * LSB);
}

fn song_marker(s: &mut Session, take: usize, pos: u64, kind: MarkerKind, song: u32) {
    let take = s.takes[take].id;
    s.add_marker_with(NewMarker {
        take,
        position_samples: pos,
        name: format!("{kind:?} {song}"),
        source: MarkerSource::Manual,
        kind: Some(kind),
        song: Some(song),
        tempo: None,
        via: None,
        mix: None,
    })
    .unwrap();
}

#[test]
fn songs_start_and_end_on_their_markers_in_setlist_order() {
    let dir = TestDir::new("songs");
    let (folder, mut s) = record(&dir, false);
    mix(&mut s, true);
    let mut l = Setlist::default();
    let b = l.add("Closer");
    let a = l.add("Opener: Live?");
    s.show.setlist = Some(l);
    // Opener 0.5 s to 1.5 s (with its end marker); Closer from 2.5 s on,
    // across the section switch, to the end of the recording.
    song_marker(&mut s, 0, RATE / 2, MarkerKind::SongStart, a);
    song_marker(&mut s, 0, 3 * RATE / 2, MarkerKind::SongEnd, a);
    song_marker(&mut s, 1, RATE / 2, MarkerKind::SongStart, b);

    let whole = run(
        &folder,
        &s,
        settings(BounceRange::Whole, BounceFormat::Wav, None),
    )
    .unwrap();
    let all = read_stereo(&whole.files[0].path);
    let r = run(
        &folder,
        &s,
        settings(BounceRange::Songs, BounceFormat::Wav, None),
    )
    .unwrap();
    assert_ne!(r.dir, whole.dir, "a new folder for each bounce");
    let got: Vec<String> = r
        .files
        .iter()
        .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    // Setlist order, numbered, sanitized like track file names.
    assert_eq!(got, ["01 Closer.wav", "02 Opener- Live-.wav"]);
    assert_eq!(names(&r.dir), ["01 Closer.wav", "02 Opener- Live-.wav"]);
    for (f, (start, end)) in r
        .files
        .iter()
        .zip([(5 * RATE / 2, 4 * RATE), (RATE / 2, 3 * RATE / 2)])
    {
        assert_eq!(f.frames, end - start);
        assert_eq!(time_reference(&f.path), start);
        let part = &all[2 * start as usize..2 * end as usize];
        assert_close(&read_stereo(&f.path), part, LSB);
    }
    assert_eq!(r.files[1].title, "Opener: Live?");

    // Sections: one file per marker-to-marker section.
    let r = run(
        &folder,
        &s,
        settings(BounceRange::Sections, BounceFormat::Wav, None),
    )
    .unwrap();
    assert_eq!(r.files.len(), 4);
    assert_eq!(
        r.files.iter().map(|f| f.frames).sum::<u64>(),
        4 * RATE - RATE / 2
    );

    // A selection.
    let r = run(
        &folder,
        &s,
        settings(
            BounceRange::Selection {
                start: RATE,
                end: 3 * RATE + 100,
            },
            BounceFormat::Wav,
            None,
        ),
    )
    .unwrap();
    let f = &r.files[0];
    assert_eq!(f.frames, 2 * RATE + 100);
    assert!(f.title.ends_with("0-00-01-0-00-03"), "{}", f.title);
    assert_close(
        &read_stereo(&f.path),
        &all[2 * RATE as usize..2 * (3 * RATE + 100) as usize],
        LSB,
    );
}

#[test]
fn normalized_bounces_meet_loudness_and_true_peak() {
    let dir = TestDir::new("loud");
    let (folder, mut s) = record(&dir, false);
    mix(&mut s, true);
    let r = run(
        &folder,
        &s,
        settings(BounceRange::Whole, BounceFormat::Wav, Some(-16.0)),
    )
    .unwrap();
    let f = &r.files[0];
    let (lufs, tp) = measure(&read_stereo(&f.path));
    assert!((lufs + 16.0).abs() <= 0.1, "{lufs} LUFS");
    assert!(tp <= MAX_TRUE_PEAK_DBTP, "{tp} dBTP");
    assert!((f.lufs - lufs).abs() < 0.01);
    assert!(f.gain_db.is_some());

    // A loud target with sharp peaks (the printed click, mixed hot): the
    // true-peak limiter does real work.
    let dir = TestDir::new("hot");
    let (folder, mut s) = record(&dir, true);
    mix(&mut s, true);
    print_click(&folder, &mut s);
    s.show.set_mix_level(&[1, 2, 3], -10.0).unwrap();
    s.show.set_mix_level(&[4], 10.0).unwrap();
    let mut st = settings(BounceRange::Whole, BounceFormat::Wav, Some(-9.0));
    st.include_click = true;
    let r = run(&folder, &s, st).unwrap();
    let f = &r.files[0];
    let (lufs, tp) = measure(&read_stereo(&f.path));
    assert!((lufs + 9.0).abs() <= 0.1, "{lufs} LUFS");
    assert!(tp <= MAX_TRUE_PEAK_DBTP, "{tp} dBTP");
    assert!(f.limited_frames > 0, "{f:?}");

    // Without normalizing, the safety limiter keeps it under full scale.
    // The click's peaks: 0.5 × +10 dB × −3 dB (centre) ≈ 1.12.
    st.normalize = None;
    s.show.set_master_db(0.0);
    let r = run(&folder, &s, st).unwrap();
    let f = &r.files[0];
    assert!(f.limited_frames > 0);
    assert!(read_stereo(&f.path).iter().all(|v| v.abs() <= 0.98 + LSB));
}

#[test]
fn flac_is_bit_exact_to_wav() {
    let dir = TestDir::new("flac");
    let (folder, mut s) = record(&dir, false);
    mix(&mut s, true);
    let wav = run(
        &folder,
        &s,
        settings(BounceRange::Whole, BounceFormat::Wav, Some(-16.0)),
    )
    .unwrap();
    let flac = run(
        &folder,
        &s,
        settings(BounceRange::Whole, BounceFormat::Flac, Some(-16.0)),
    )
    .unwrap();
    let f = &flac.files[0];
    assert_eq!(f.path.extension().unwrap(), "flac");
    let bytes = std::fs::read(&f.path).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");
    for tag in ["TITLE=Tour ", "ALBUM=Tour ", "ENCODER=Open Soundcheck MT"] {
        assert!(
            bytes.windows(tag.len()).any(|w| w == tag.as_bytes()),
            "{tag}"
        );
    }

    let info = probe(&f.path).unwrap();
    assert_eq!(info.channels, 2);
    assert_eq!(info.sample_rate, RATE as u32);
    assert_eq!(info.frames, Some(4 * RATE));
    let want = read_stereo(&wav.files[0].path);
    let media = dir.0.join("decoded");
    for c in 0..2 {
        let cancel = AtomicBool::new(false);
        let out = convert(
            &ConvertRequest {
                source: f.path.clone(),
                dir: media.clone(),
                stem: format!("ch{c}"),
                sample_rate: RATE as u32,
                channels: ChannelChoice::Channel(c),
            },
            &cancel,
            |_, _| {},
        )
        .unwrap();
        let mut r = WavReader::open(&out.path).unwrap();
        let mut got = vec![0.0; r.info().num_samples as usize];
        r.read_f32(&mut got).unwrap();
        let chan: Vec<f32> = want.iter().skip(c).step_by(2).copied().collect();
        assert_eq!(got, chan, "channel {c}");
    }
}

#[test]
fn cancel_leaves_only_finished_files_and_nothing_is_overwritten() {
    let dir = TestDir::new("cancel");
    let (folder, mut s) = record(&dir, false);
    mix(&mut s, false);
    for (take, pos) in [(0, 0), (0, RATE), (1, 0), (1, RATE)] {
        let id = s.takes[take].id;
        s.add_marker(id, pos, &format!("Part {take}{pos}")).unwrap();
    }
    let cancel = AtomicBool::new(false);
    let mut finished = Vec::new();
    let r = bounce(
        &folder,
        &s,
        settings(BounceRange::Sections, BounceFormat::Flac, Some(-16.0)),
        None,
        &cancel,
        |_, _, _| {},
        |f| {
            finished.push(f.path.clone());
            cancel.store(true, Ordering::Relaxed);
        },
    );
    assert!(matches!(r, Err(EngineError::BounceCancelled)), "{r:?}");
    assert_eq!(finished.len(), 1);
    let dirs = names(&folder.exports_dir());
    assert_eq!(dirs.len(), 1);
    let bounce_dir = folder.exports_dir().join(&dirs[0]);
    assert_eq!(names(&bounce_dir), ["01 Part 00.flac"]);
    let kept = snapshot(&bounce_dir);

    // A second bounce gets its own folder and leaves the first alone.
    let r = run(
        &folder,
        &s,
        settings(BounceRange::Sections, BounceFormat::Flac, Some(-16.0)),
    )
    .unwrap();
    assert_eq!(r.files.len(), 4);
    assert_ne!(r.dir, bounce_dir);
    assert_eq!(snapshot(&bounce_dir), kept);

    // Nothing to bounce.
    let mut empty = s.clone();
    empty.markers.clear();
    assert!(matches!(
        run(
            &folder,
            &empty,
            settings(BounceRange::Songs, BounceFormat::Wav, None)
        ),
        Err(EngineError::NothingToBounce(_))
    ));
}

/// Writes a "printed" click file for track 4 into each take (as the print
/// ring would) and lists it in the session.
fn print_click(folder: &RecordingFolder, s: &mut Session) {
    for t in &mut s.takes {
        let name = format!("Click_{:03}.wav", t.id);
        let path = folder.root().join(&t.folder).join(&name);
        let spec = WavSpec {
            sample_rate: RATE as u32,
            format: SampleFormat::Pcm24,
        };
        let bext = Bext::new("click", t.start_sample, std::time::SystemTime::now());
        let mut w = WavWriter::create_new(&path, spec, &bext, WriterOptions::default()).unwrap();
        // A beat every 0.25 s: 100 samples of 0.5.
        let v: Vec<f32> = (0..t.length_samples)
            .map(|i| {
                if (t.start_sample + i) % 12_000 < 100 {
                    0.5
                } else {
                    0.0
                }
            })
            .collect();
        w.write_samples(&v).unwrap();
        w.finish().unwrap();
        t.files.push(TakeFile {
            track_id: 4,
            file: name,
            stats: None,
        });
    }
}

#[test]
fn the_click_is_its_printed_lane_and_only_when_asked_for() {
    let dir = TestDir::new("click");
    let (folder, mut s) = record(&dir, true);
    mix(&mut s, false);
    s.show.set_pan(&[4], -1.0).unwrap();
    // The play offset moves play tracks later, the click with them.
    s.show.play_offset_ms = 1;
    print_click(&folder, &mut s);

    let off = run(
        &folder,
        &s,
        settings(BounceRange::Whole, BounceFormat::Wav, None),
    )
    .unwrap();
    assert!(off.problems.is_empty(), "{:?}", off.problems);
    let want = expected(&folder, &s, &[(1, 0), (2, 0), (3, 0)], None);
    assert_close(&read_stereo(&off.files[0].path), &want, 1.5 * LSB);

    let mut st = settings(BounceRange::Whole, BounceFormat::Wav, None);
    st.include_click = true;
    let on = run(&folder, &s, st).unwrap();
    assert!(on.problems.is_empty(), "{:?}", on.problems);
    let want = expected(&folder, &s, &[(1, 0), (2, 0), (3, 0), (4, 48)], None);
    assert_close(&read_stereo(&on.files[0].path), &want, 1.5 * LSB);

    // Without a printed click there is none, and the bounce says so.
    for t in &mut s.takes {
        t.files.retain(|f| f.track_id != 4);
    }
    let r = run(&folder, &s, st).unwrap();
    assert_eq!(r.problems.len(), 1);
    assert_close(
        &read_stereo(&r.files[0].path),
        &read_stereo(&off.files[0].path),
        0.0,
    );
}

/// Decodes one channel of an audio file with the media converter (which
/// trims an MP3's encoder delay and padding from its LAME header).
fn decode(path: &Path, channel: usize, rate: u32, dir: &Path) -> Vec<f32> {
    let cancel = AtomicBool::new(false);
    let out = convert(
        &ConvertRequest {
            source: path.to_path_buf(),
            dir: dir.to_path_buf(),
            stem: format!("ch{channel}"),
            sample_rate: rate,
            channels: ChannelChoice::Channel(channel),
        },
        &cancel,
        |_, _| {},
    )
    .unwrap();
    let mut r = WavReader::open(&out.path).unwrap();
    let mut v = vec![0.0; r.info().num_samples as usize];
    r.read_f32(&mut v).unwrap();
    v
}

/// The lag (−40..=40) at which `got` best matches `want`, and the error
/// level there in dB below `want`.
fn best_lag(got: &[f32], want: &[f32]) -> (i64, f64) {
    let score = |lag: i64| -> (f64, f64) {
        let (mut num, mut err, mut pow) = (0.0, 0.0, 0.0);
        for (i, &w) in want.iter().enumerate() {
            let j = i as i64 + lag;
            let g = if j >= 0 {
                got.get(j as usize).copied().unwrap_or(0.0)
            } else {
                0.0
            };
            num += f64::from(g * w);
            err += f64::from(g - w).powi(2);
            pow += f64::from(w).powi(2);
        }
        (num, 10.0 * (pow / err.max(1e-30)).log10())
    };
    let lag = (-40..=40)
        .max_by(|&a, &b| score(a).0.total_cmp(&score(b).0))
        .unwrap();
    (lag, score(lag).1)
}

#[test]
fn mp3_is_tagged_gapless_and_aligned_after_the_encoder_delay() {
    let dir = TestDir::new("mp3");
    let (folder, mut s) = record(&dir, false);
    mix(&mut s, true);
    let wav = run(
        &folder,
        &s,
        settings(BounceRange::Whole, BounceFormat::Wav, Some(-16.0)),
    )
    .unwrap();
    let mp3 = run(
        &folder,
        &s,
        settings(BounceRange::Whole, BounceFormat::Mp3, Some(-16.0)),
    )
    .unwrap();
    let f = &mp3.files[0];
    assert_eq!(f.path.extension().unwrap(), "mp3");
    let bytes = std::fs::read(&f.path).unwrap();
    // ID3v2.3, then LAME's Info frame (CBR) with the encoder delay.
    assert_eq!(&bytes[..4], b"ID3\x03");
    let tag_len = 10
        + ((usize::from(bytes[6]) << 21)
            | (usize::from(bytes[7]) << 14)
            | (usize::from(bytes[8]) << 7)
            | usize::from(bytes[9]));
    assert_eq!(bytes[tag_len], 0xFF, "a frame follows the tag");
    let first = &bytes[tag_len..tag_len + 1000];
    assert!(first.windows(4).any(|w| w == b"Info"), "Info header");
    assert!(first.windows(4).any(|w| w == b"LAME"), "LAME extension");
    for id in [&b"TIT2"[..], b"TALB", b"TYER", b"TSSE"] {
        assert!(bytes[..tag_len].windows(4).any(|w| w == id));
    }
    // 256 kbps CBR: about 32 kB/s.
    let kbps = (bytes.len() - tag_len) as f64 * 8.0 / 4.0 / 1000.0;
    assert!((240.0..275.0).contains(&kbps), "{kbps} kbps");

    let info = probe(&f.path).unwrap();
    assert_eq!(info.sample_rate, RATE as u32);
    assert_eq!(info.frames, Some(4 * RATE), "delay and padding removed");
    let want = read_stereo(&wav.files[0].path);
    for c in 0..2 {
        let got = decode(&f.path, c, RATE as u32, &dir.0.join("decoded"));
        assert_eq!(got.len() as u64, 4 * RATE);
        let chan: Vec<f32> = want.iter().skip(c).step_by(2).copied().collect();
        let (lag, snr) = best_lag(&got, &chan);
        assert_eq!(lag, 0, "channel {c} is aligned");
        assert!(snr > 20.0, "channel {c}: {snr:.1} dB");
    }
}

#[test]
fn mp3_above_48k_is_resampled_to_48k_and_stays_aligned() {
    let dir = TestDir::new("mp3-96k");
    let (folder, mut s) = record_at(&dir, false, 96_000);
    mix(&mut s, false);
    let wav = run(
        &folder,
        &s,
        settings(BounceRange::Whole, BounceFormat::Wav, None),
    )
    .unwrap();
    let mut st = settings(BounceRange::Whole, BounceFormat::Mp3, None);
    st.mp3_kbps = 320;
    let mp3 = run(&folder, &s, st).unwrap();
    let f = &mp3.files[0];
    let info = probe(&f.path).unwrap();
    assert_eq!(info.sample_rate, 48_000);
    assert_eq!(info.frames, Some(4 * 48_000));
    // The 96 kHz WAV, every other frame: the sines are far below 24 kHz.
    let want = read_stereo(&wav.files[0].path);
    let got = decode(&f.path, 0, 48_000, &dir.0.join("decoded"));
    let chan: Vec<f32> = want.iter().step_by(4).copied().collect();
    let (lag, snr) = best_lag(&got, &chan);
    assert_eq!(lag, 0);
    assert!(snr > 20.0, "{snr:.1} dB");
}
