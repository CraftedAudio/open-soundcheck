// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 6 acceptance tests: software loopback on the fake device.
//! A counter signal is recorded, played back, and each output channel is
//! decoded to check routing (FR-08, FR-21, FR-22), loop and seek (FR-09),
//! mute/solo, take ranges (FR-14), underruns and peak loading (FR-12).

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use osmt_core::{RecordingFolder, Session, ShowConfig, MIX_OFF_DB};
use osmt_engine::*;
use osmt_wav::peaks::{peaks_from_wav, read_peaks};

// Any allocation inside an audio callback aborts this test binary.
// Debug builds only: assert_no_alloc compiles the checker out of release.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-play-{name}-{}-{}",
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

fn fake(channels: u16, speed: FakeSpeed) -> Device {
    Device::fake(FakeConfig {
        channels,
        buffer_frames: B as u32,
        signal: FakeSignal::Counter,
        speed,
        ..FakeConfig::default()
    })
}

/// Records tracks 1..=n on channels 1..=n of an n-channel fake device:
/// `first` blocks, a splice, then `second` blocks. Device frame i of
/// channel c is `counter_sample(c, i)`, and recording starts at frame 0, so
/// timeline position p of track c is `counter_sample(c, p)`.
fn record(dir: &TestDir, n: u16, first: usize, second: usize) -> (RecordingFolder, Session) {
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let mut show = ShowConfig::new("loop", usize::from(n)).unwrap();
    show.arm_all(None);
    let mut rec = Recorder::open(
        &fake(n, FakeSpeed::Manual),
        &InputConfig::default(),
        RecorderOptions::default(),
    )
    .unwrap();
    rec.record(folder.clone(), Session::new(show, None))
        .unwrap();
    rec.input_mut().step(first).unwrap();
    if second > 0 {
        rec.splice().unwrap();
        rec.input_mut().step(second).unwrap();
    }
    let s = rec.stop().unwrap();
    (folder, s)
}

fn open_player(
    out_channels: u16,
    folder: &RecordingFolder,
    s: &Session,
    opts: PlayerOptions,
) -> Player {
    Player::open(
        &fake(out_channels, FakeSpeed::Manual),
        &OutputConfig::default(),
        folder,
        s,
        opts,
    )
    .unwrap()
}

fn wait_buffered(p: &Player) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !p.is_buffered() {
        assert!(Instant::now() < deadline, "player never buffered");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// After a seek or loop change on a manual device: keep the callback
/// running (it acknowledges the flush, which the reader handles
/// asynchronously) until the refill is buffered. Paused while waiting, so
/// these steps never consume audio from the new position.
fn settle(p: &mut Player) {
    let was_playing = p.is_playing();
    p.pause();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !p.is_buffered() {
        assert!(
            Instant::now() < deadline,
            "player never buffered after a seek"
        );
        p.step(1).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    if was_playing {
        p.play();
    }
}

/// Output channel `ch` (1-based) of interleaved output with `oc` channels.
fn channel(out: &[f32], oc: usize, ch: usize) -> Vec<f32> {
    out.chunks_exact(oc).map(|f| f[ch - 1]).collect()
}

fn expect_counter(samples: &[f32], track_channel: u16, first_pos: u64) {
    for (i, &s) in samples.iter().enumerate() {
        let want = counter_sample(track_channel, first_pos + i as u64);
        assert_eq!(
            s,
            want,
            "sample {i}: track ch {track_channel}, pos {}",
            first_pos + i as u64
        );
    }
}

// ---------------------------------------------------------------- loopback

#[test]
fn loopback_has_no_channel_offset_and_plays_through_a_splice() {
    let dir = TestDir::new("loopback");
    let (folder, s) = record(&dir, 4, 50, 50); // 6400 frames, splice at 3200
    let mut p = open_player(6, &folder, &s, PlayerOptions::default());
    assert_eq!(p.routes().len(), 4);
    wait_buffered(&p);
    p.play();
    let out = p.step(110).unwrap(); // 7040 frames
    for ch in 1..=4u16 {
        let x = channel(&out, 6, usize::from(ch));
        expect_counter(&x[..6400], ch, 0);
        assert!(x[6400..].iter().all(|&v| v == 0.0), "silence after the end");
    }
    for ch in 5..=6 {
        assert!(
            channel(&out, 6, ch).iter().all(|&v| v == 0.0),
            "unused output {ch}"
        );
    }
    assert_eq!(p.position(), 6400);
    assert!(!p.is_playing());
    assert_eq!(
        p.events().recv_timeout(Duration::from_secs(5)),
        Ok(PlayerEvent::Ended)
    );
    assert_eq!(p.underrun_frames(), 0);
}

#[test]
fn remapped_tracks_play_on_their_current_channel() {
    // Recorded on one console; on another, Kick (track 1) moves to ch 6 and
    // track 4 to ch 1 (FR-20, FR-21).
    let dir = TestDir::new("remap");
    let (folder, mut s) = record(&dir, 4, 20, 0);
    s.show.set_channel(1, 6).unwrap();
    s.show.set_channel(4, 1).unwrap();
    let mut p = open_player(6, &folder, &s, PlayerOptions::default());
    wait_buffered(&p);
    p.play();
    let out = p.step(20).unwrap();
    expect_counter(&channel(&out, 6, 6), 1, 0);
    expect_counter(&channel(&out, 6, 1), 4, 0);
    expect_counter(&channel(&out, 6, 2), 2, 0);
    assert!(channel(&out, 6, 4).iter().all(|&v| v == 0.0));
}

#[test]
fn tracks_sharing_a_channel_are_summed() {
    let dir = TestDir::new("sum");
    let (folder, mut s) = record(&dir, 2, 10, 0);
    s.show.set_channel(2, 1).unwrap();
    let mut p = open_player(2, &folder, &s, PlayerOptions::default());
    wait_buffered(&p);
    p.play();
    let out = p.step(10).unwrap();
    for (i, v) in channel(&out, 2, 1).iter().enumerate() {
        assert_eq!(
            *v,
            counter_sample(1, i as u64) + counter_sample(2, i as u64)
        );
    }
}

#[test]
fn fr22_tracks_above_the_output_count_are_skipped() {
    let dir = TestDir::new("fr22");
    let (folder, mut s) = record(&dir, 4, 10, 0);
    s.show.set_channel(1, 5).unwrap();
    let p = open_player(2, &folder, &s, PlayerOptions::default());
    let ids: Vec<u32> = p.routes().iter().map(|r| r.track_id).collect();
    assert_eq!(ids, [2]);
    s.show.set_channel(2, 9).unwrap();
    assert!(matches!(
        Player::open(
            &fake(2, FakeSpeed::Manual),
            &OutputConfig::default(),
            &folder,
            &s,
            PlayerOptions::default()
        ),
        Err(EngineError::NothingToPlay)
    ));
}

// ------------------------------------------------------------ seek / loop

#[test]
fn seek_lands_on_the_exact_sample() {
    let dir = TestDir::new("seek");
    let (folder, s) = record(&dir, 2, 100, 0);
    let mut p = open_player(2, &folder, &s, PlayerOptions::default());
    p.seek(3000);
    settle(&mut p);
    p.play();
    let out = p.step(10).unwrap();
    expect_counter(&channel(&out, 2, 2), 2, 3000);
    assert_eq!(p.position(), 3640);

    // Seek while playing: silence until refilled, then the exact sample.
    p.seek(5000);
    settle(&mut p);
    let out = p.step(5).unwrap();
    expect_counter(&channel(&out, 2, 1), 1, 5000);
    assert_eq!(
        p.underrun_frames(),
        0,
        "refill after seek is not an underrun"
    );
}

#[test]
fn loop_is_seamless_and_sample_exact() {
    let dir = TestDir::new("loop");
    let (folder, s) = record(&dir, 2, 100, 0);
    let mut p = open_player(2, &folder, &s, PlayerOptions::default());
    p.set_loop(Some((1000, 1500)));
    assert_eq!(p.position(), 1000, "playhead moved into the loop");
    settle(&mut p);
    p.play();
    let out = p.step(40).unwrap(); // 2560 frames = 5.12 loops
    for (i, v) in channel(&out, 2, 1).iter().enumerate() {
        assert_eq!(*v, counter_sample(1, 1000 + (i as u64 % 500)), "frame {i}");
    }
    // Loop off: playback continues from the playhead to the end.
    p.set_loop(None);
    settle(&mut p);
    let pos = p.position();
    let out = p.step(5).unwrap();
    expect_counter(&channel(&out, 2, 1), 1, pos);
}

#[test]
fn loop_between_markers_uses_the_session_sections() {
    let dir = TestDir::new("markerloop");
    let (folder, mut s) = record(&dir, 1, 100, 0);
    s.add_marker(1, 2000, "Song 1").unwrap();
    s.add_marker(1, 4000, "Song 2").unwrap();
    let mut p = open_player(1, &folder, &s, PlayerOptions::default());
    p.seek(2500);
    let section = s.marker_section(2500);
    assert_eq!(section, (2000, 4000));
    p.set_loop(Some(section));
    settle(&mut p);
    p.play();
    let out = p.step(70).unwrap(); // 4480 frames
    for (i, v) in out.iter().enumerate() {
        // The playhead was inside the loop, so playback starts there.
        let pos = 2000 + ((500 + i as u64) % 2000);
        assert_eq!(*v, counter_sample(1, pos), "frame {i}");
    }
}

// ------------------------------------------------------------ mute / solo

#[test]
fn mute_and_solo_ramp_within_one_block() {
    let dir = TestDir::new("mute");
    let (folder, s) = record(&dir, 3, 100, 0);
    let mut p = open_player(3, &folder, &s, PlayerOptions::default());
    wait_buffered(&p);
    p.play();
    p.step(5).unwrap();
    p.set_mute(1, true).unwrap();
    let ramp = p.step(1).unwrap();
    let ch1 = channel(&ramp, 3, 1);
    assert!(
        ch1[0] > 0.0 && ch1[B - 1] == 0.0,
        "ramps down over one block"
    );
    let out = p.step(2).unwrap();
    assert!(channel(&out, 3, 1).iter().all(|&v| v == 0.0));
    expect_counter(&channel(&out, 3, 2), 2, 6 * B as u64);

    p.set_solo(3, true).unwrap();
    p.step(1).unwrap();
    let out = p.step(2).unwrap();
    assert!(channel(&out, 3, 2).iter().all(|&v| v == 0.0), "not soloed");
    expect_counter(&channel(&out, 3, 3), 3, 9 * B as u64);
    assert_eq!(p.mute_solo(3), Some((false, true)));

    p.set_solo(3, false).unwrap();
    p.set_mute(1, false).unwrap();
    p.step(1).unwrap();
    let out = p.step(1).unwrap();
    expect_counter(&channel(&out, 3, 1), 1, 12 * B as u64);
    assert!(p.set_mute(99, true).is_err());
}

#[test]
fn playback_meters_follow_each_track_after_mute() {
    let dir = TestDir::new("meters");
    let (folder, s) = record(&dir, 3, 100, 0);
    let mut p = open_player(3, &folder, &s, PlayerOptions::default());
    wait_buffered(&p);
    p.set_mute(2, true).unwrap();
    p.play();
    p.step(1).unwrap(); // the mute ramp
    let m = p.meters().clone();
    assert_eq!(m.channels(), 3);
    for i in 0..3 {
        m.take_peak(i);
    }
    let out = p.step(4).unwrap();
    for (i, ch) in [(0usize, 1usize), (2, 3)] {
        let want = channel(&out, 3, ch)
            .iter()
            .fold(0.0f32, |a, v| a.max(v.abs()));
        assert_eq!(m.take_peak(i), want, "track lane {i}");
    }
    assert_eq!(m.take_peak(1), 0.0, "muted track reads silence");
}

// ---------------------------------------------------------- takes / ranges

#[test]
fn a_single_take_can_be_played() {
    let dir = TestDir::new("take");
    let (folder, s) = record(&dir, 2, 30, 20); // take 2 = [1920, 3200)
    let range = s.take_range(2).unwrap();
    assert_eq!(range, (1920, 3200));
    let mut p = open_player(
        2,
        &folder,
        &s,
        PlayerOptions {
            range: Some(range),
            ..PlayerOptions::default()
        },
    );
    assert_eq!(p.position(), 1920);
    wait_buffered(&p);
    p.play();
    let out = p.step(25).unwrap();
    let ch1 = channel(&out, 2, 1);
    expect_counter(&ch1[..1280], 1, 1920);
    assert!(ch1[1280..].iter().all(|&v| v == 0.0));
    assert_eq!(
        p.events().recv_timeout(Duration::from_secs(5)),
        Ok(PlayerEvent::Ended)
    );

    // Play again at the end: starts over from the range start.
    p.play();
    settle(&mut p);
    let out = p.step(2).unwrap();
    expect_counter(&channel(&out, 2, 2), 2, 1920);
}

#[test]
fn reader_falling_behind_counts_underruns() {
    let dir = TestDir::new("underrun");
    let (folder, s) = record(&dir, 1, 100, 0);
    let mut p = open_player(
        1,
        &folder,
        &s,
        PlayerOptions {
            ring_seconds: 0.05, // 2400 frames
            prefill_seconds: 0.01,
            range: None,
        },
    );
    wait_buffered(&p);
    std::thread::sleep(Duration::from_millis(200)); // let the ring fill up
    p.set_reader_paused(true);
    std::thread::sleep(Duration::from_millis(50));
    p.play();
    let out = p.step(60).unwrap(); // 3840 frames, only 2400 buffered
    expect_counter(&out[..2400], 1, 0);
    assert!(out[2400..].iter().all(|&v| v == 0.0));
    assert_eq!(p.underrun_frames(), 1440);
    p.set_reader_paused(false);
}

#[test]
fn threaded_playback_of_64_tracks_reaches_the_end_without_underruns() {
    let dir = TestDir::new("threaded");
    let (folder, s) = record(&dir, 64, 300, 300); // 38 400 frames
    let p = Player::open(
        &fake(64, FakeSpeed::Unthrottled),
        &OutputConfig::default(),
        &folder,
        &s,
        PlayerOptions::default(),
    )
    .unwrap();
    wait_buffered(&p);
    p.play();
    assert_eq!(
        p.events().recv_timeout(Duration::from_secs(30)),
        Ok(PlayerEvent::Ended)
    );
    assert_eq!(p.position(), 38_400);
    assert_eq!(p.underrun_frames(), 0);
}

// ------------------------------------------------------------------- peaks

#[test]
fn missing_and_stale_peak_files_are_rebuilt() {
    let dir = TestDir::new("peaks");
    let (folder, s) = record(&dir, 3, 40, 10);
    let t1 = &s.takes[0];
    std::fs::remove_file(folder.peaks_path(1, &t1.files[0].file)).unwrap();
    std::fs::write(folder.peaks_path(1, &t1.files[1].file), b"garbage").unwrap();

    let loader = PeakLoader::spawn(folder.clone(), &s).unwrap();
    let results: Vec<PeakResult> = loader.results().iter().collect();
    assert_eq!(results.len(), 6);
    for r in results {
        let take = s.take(r.take).unwrap();
        let file = take
            .files
            .iter()
            .find(|f| f.track_id == r.track_id)
            .unwrap();
        let wav = folder.root().join(&take.folder).join(&file.file);
        let want = peaks_from_wav(&wav).unwrap();
        assert_eq!(r.peaks.unwrap(), want);
        // The cache on disk is valid again.
        assert_eq!(
            read_peaks(folder.peaks_path(r.take, &file.file), take.length_samples).unwrap(),
            want
        );
    }
}

// ------------------------------------------------------------- play tracks

/// Media sample `i` of a ramp: exact in f32 and never 0.
fn ramp(i: u64) -> f32 {
    (i + 1) as f32 / (1u32 << 20) as f32
}

fn write_media(path: &std::path::Path, samples: &[f32]) {
    let spec = osmt_wav::WavSpec {
        sample_rate: 48_000,
        format: osmt_wav::SampleFormat::F32,
    };
    let bext = osmt_wav::Bext::new("media", 0, std::time::SystemTime::now());
    let mut w =
        osmt_wav::WavWriter::create_new(path, spec, &bext, osmt_wav::WriterOptions::default())
            .unwrap();
    w.write_samples(samples).unwrap();
    w.finish().unwrap();
}

/// Two recording runs of 3 tracks (2560 frames each, the second starting
/// at timeline 2560); then track 3 becomes a play track with a fixed
/// segment at 10 ms (each run) and a segment tied to song 1 at +2 ms, and
/// song 1 starts at timeline 3560. Media in `<dir>/Show/Show Media`.
fn play_session(dir: &TestDir) -> (RecordingFolder, Session, Vec<f32>, Vec<f32>) {
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let mut show = ShowConfig::new("play", 3).unwrap();
    show.arm_all(None);
    let mut rec = Recorder::open(
        &fake(3, FakeSpeed::Manual),
        &InputConfig::default(),
        RecorderOptions::default(),
    )
    .unwrap();
    rec.record(folder.clone(), Session::new(show, None))
        .unwrap();
    rec.input_mut().step(40).unwrap();
    let s = rec.stop().unwrap();
    rec.record(folder.clone(), s).unwrap();
    rec.input_mut().step(40).unwrap();
    let mut s = rec.stop().unwrap();
    assert_eq!(
        s.run_starts(),
        [osmt_core::Run::at(0), osmt_core::Run::at(2560)]
    );

    let show_dir = dir.0.join("Show");
    std::fs::create_dir_all(show_dir.join("Show Media")).unwrap();
    let fixed: Vec<f32> = (0..200).map(ramp).collect();
    let tied: Vec<f32> = (0..100).map(|i| -ramp(i)).collect();
    write_media(&show_dir.join("Show Media").join("fixed.wav"), &fixed);
    write_media(&show_dir.join("Show Media").join("tied.wav"), &tied);
    let mut setlist = osmt_core::Setlist::default();
    let song = setlist.add("Opener");
    s.show.setlist = Some(setlist);
    s.show.set_mode(3, osmt_core::TrackMode::Play).unwrap();
    s.show
        .add_segment(
            3,
            "Show Media/fixed.wav",
            osmt_core::Anchor::Fixed { time_s: 0.01 },
        )
        .unwrap();
    s.show
        .add_segment(
            3,
            "Show Media/tied.wav",
            osmt_core::Anchor::Tied {
                song,
                offset_s: 0.002,
            },
        )
        .unwrap();
    let take2 = s.takes[1].id;
    s.add_marker_with(osmt_core::NewMarker {
        take: take2,
        position_samples: 1000,
        name: "Opener".into(),
        source: osmt_core::MarkerSource::Go,
        kind: Some(osmt_core::MarkerKind::SongStart),
        tempo: None,
        song: Some(song),
        via: None,
        mix: None,
    })
    .unwrap();
    s.show_folder = Some(osmt_core::ShowFolder::new(&show_dir, folder.root()));
    (folder, s, fixed, tied)
}

/// The play track's expected output over the timeline `[0, len)`.
fn play_expected(len: usize, items: &[(usize, &[f32])]) -> Vec<f32> {
    let mut v = vec![0.0f32; len];
    for &(at, data) in items {
        for (i, &x) in data.iter().enumerate() {
            if at + i < len {
                v[at + i] += x;
            }
        }
    }
    v
}

#[test]
fn play_tracks_play_their_segments_from_current_positions() {
    let dir = TestDir::new("playtracks");
    let (folder, s, fixed, tied) = play_session(&dir);
    let mut p = open_player(3, &folder, &s, PlayerOptions::default());
    assert!(p.routes()[2].play);
    wait_buffered(&p);
    p.play();
    let out = p.step(80).unwrap(); // the whole 5120-frame timeline
    expect_counter(&channel(&out, 3, 1), 1, 0);
    expect_counter(&channel(&out, 3, 2), 2, 0);
    // Fixed at 480 from each run start (0, 2560); tied at the song start
    // 3560 + 96. Track 3's own old recording is not played.
    let want = play_expected(5120, &[(480, &fixed), (3040, &fixed), (3656, &tied)]);
    assert_eq!(channel(&out, 3, 3), want);
    assert_eq!(p.underrun_frames(), 0);
    assert_eq!(p.play_limited(), 0);
}

#[test]
fn play_offset_seek_loop_and_moves_while_playing() {
    let dir = TestDir::new("playmove");
    let (folder, mut s, fixed, tied) = play_session(&dir);
    // The play offset shifts play tracks in playback: +1 ms = 48 frames.
    s.show.play_offset_ms = 1;
    let mut p = open_player(3, &folder, &s, PlayerOptions::default());
    p.seek(3000);
    settle(&mut p);
    p.play();
    let out = p.step(15).unwrap(); // 3000..3960
    let want = play_expected(5120, &[(528, &fixed), (3088, &fixed), (3704, &tied)]);
    assert_eq!(channel(&out, 3, 3), want[3000..3960]);

    // Loop over the second run's fixed segment.
    p.set_loop(Some((3000, 3300)));
    settle(&mut p);
    let out = p.step(15).unwrap(); // 960 frames = 3.2 loops
    for (i, &v) in channel(&out, 3, 3).iter().enumerate() {
        assert_eq!(v, want[3000 + i % 300], "loop frame {i}");
    }
    p.set_loop(None);
    settle(&mut p);

    // Unlocked: move the fixed segment to 20 ms and the offset back to 0,
    // while playing. Heard from the playhead on, at once.
    s.show.play_offset_ms = 0;
    let id = s.show.segments()[0].id;
    s.show
        .set_anchor(id, osmt_core::Anchor::Fixed { time_s: 0.02 })
        .unwrap();
    p.seek(2900);
    settle(&mut p);
    p.set_play_tracks(&s, None);
    settle(&mut p);
    let pos = p.position() as usize;
    let out = p.step(20).unwrap();
    let want = play_expected(5120, &[(960, &fixed), (3520, &fixed), (3656, &tied)]);
    assert_eq!(channel(&out, 3, 3), want[pos..pos + 1280]);
    expect_counter(&channel(&out, 3, 1), 1, pos as u64);
    assert_eq!(p.underrun_frames(), 0);
}

#[test]
fn missing_play_media_is_reported_and_silent() {
    let dir = TestDir::new("playmissing");
    let (folder, mut s, _, _) = play_session(&dir);
    s.show_folder = None;
    let mut p = open_player(3, &folder, &s, PlayerOptions::default());
    match p.events().recv_timeout(Duration::from_secs(5)) {
        Ok(PlayerEvent::Error(e)) => assert!(e.contains("media folder"), "{e}"),
        e => panic!("{e:?}"),
    }
    wait_buffered(&p);
    p.play();
    let out = p.step(80).unwrap();
    assert!(channel(&out, 3, 3).iter().all(|&v| v == 0.0));
    expect_counter(&channel(&out, 3, 1), 1, 0);
}

#[test]
fn record_tracks_play_at_unity_whatever_their_mix() {
    // FR-34/FR-38 v0.6: the mix never reaches the device outputs; record
    // tracks play sample-exact from the first sample. An output gain set
    // on a route ramps over one block; the recorded files are not touched.
    let dir = TestDir::new("unity");
    let (folder, mut s) = record(&dir, 3, 40, 0);
    let wav = std::fs::read(
        folder
            .root()
            .join(&s.takes[0].folder)
            .join(&s.takes[0].files[0].file),
    )
    .unwrap();
    s.show.set_mix_level(&[1], -6.0).unwrap();
    s.show.set_mix_invert(&[2], true).unwrap();
    s.show.set_mix_mute(&[3], true).unwrap();
    s.show.set_pan(&[1, 2], 1.0).unwrap();
    s.show.set_master_db(MIX_OFF_DB);
    // A record track never has a send level.
    s.show.set_send(&[1], -6.0).unwrap();
    let mut p = open_player(3, &folder, &s, PlayerOptions::default());
    wait_buffered(&p);
    p.play();
    let out = p.step(4).unwrap();
    for id in 1..=3 {
        expect_counter(&channel(&out, 3, id), id as u16, 0);
    }

    p.set_output_gain(3, 0.5).unwrap();
    p.step(1).unwrap(); // the ramp
    let out = p.step(2).unwrap();
    expect_counter(&channel(&out, 3, 1), 1, 5 * B as u64);
    for (i, &v) in channel(&out, 3, 3).iter().enumerate() {
        assert_eq!(v, counter_sample(3, 5 * B as u64 + i as u64) * 0.5);
    }
    assert!(p.set_output_gain(99, 1.0).is_err());
    drop(p);
    let after = std::fs::read(
        folder
            .root()
            .join(&s.takes[0].folder)
            .join(&s.takes[0].files[0].file),
    )
    .unwrap();
    assert_eq!(after, wav, "the recording is unchanged");
}
