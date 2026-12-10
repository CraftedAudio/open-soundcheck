// SPDX-License-Identifier: GPL-3.0-or-later

//! FR-37 golden files: a recording with splices, a printed play track,
//! colors, a base mix (FR-38), lane order, markers, a song region and a
//! tempo map, written as a Reaper project and as DAWproject XML; the
//! project for a selection export spanning a splice; section mixes
//! (FR-40) as Reaper envelopes; and projects with the mix left out. Set `OSMT_BLESS=1` to rewrite
//! the golden files after a deliberate change (then check them by hand and
//! in the DAW).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Read;
use std::path::{Path, PathBuf};

use osmt_core::daw::{DawItem, DawTempo};
use osmt_core::{
    write_daw_project, DawFormat, DawProject, MarkerKind, MarkerSource, MarkerTempo, MixEdit,
    MixSnapshot, NewMarker, Session, ShowConfig, Take, TakeFile, TrackMix, TrackMode, MIX_OFF_DB,
};

const RATE: u32 = 48_000;

fn golden(name: &str, got: &str) {
    // The app version changes with every release, the project does not.
    let got = got.replace(
        &format!("version=\"{}\"", env!("CARGO_PKG_VERSION")),
        "version=\"VERSION\"",
    );
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(name);
    if std::env::var_os("OSMT_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (run with OSMT_BLESS=1)", path.display()))
        .replace("\r\n", "\n");
    assert_eq!(got, want, "{name} differs from the golden file");
}

fn take(id: u32, start: u64, len: u64, spliced: bool, tracks: &[(u32, &str)]) -> Take {
    Take {
        id,
        name: None,
        started_at: "2026-12-05T20:01:13Z".into(),
        start_sample: start,
        length_samples: len,
        folder: format!("Audio/T{id:03}"),
        spliced,
        pre_roll_samples: 0,
        files: tracks
            .iter()
            .map(|&(t, name)| TakeFile {
                track_id: t,
                file: format!("{name}_{id:03}.wav"),
                stats: None,
            })
            .collect(),
    }
}

fn marker(
    s: &mut Session,
    take: u32,
    pos: u64,
    name: &str,
    kind: Option<MarkerKind>,
    song: Option<u32>,
    tempo: Option<(f64, [u8; 2])>,
) {
    s.add_marker_with(NewMarker {
        take,
        position_samples: pos,
        name: name.into(),
        source: MarkerSource::Manual,
        kind,
        song,
        tempo: tempo.and_then(|(b, t)| MarkerTempo::new(b, t)),
        via: None,
        mix: None,
    })
    .unwrap();
}

/// Four tracks in lane order 3, 1, 2, 4 (4 a printed play track with a
/// −3.5 dB send level, never exported), three takes (2 spliced, 3 a new
/// run after a stop), markers with a song region and two tempos. Base mix:
/// Kick In −4.5 dB 30 L, Snare muted, Vocal inverted 25 R, Click −10 dB.
fn session() -> Session {
    let mut sh = ShowConfig::new("Seattle", 4).unwrap();
    sh.sample_rate = RATE;
    sh.rename(1, "Kick In").unwrap();
    sh.rename(2, "Snare").unwrap();
    sh.rename(3, "Vocal \"Lead\"").unwrap();
    sh.rename(4, "Click").unwrap();
    sh.set_mode(4, TrackMode::Play).unwrap();
    sh.set_print(4, true).unwrap();
    sh.set_color(&[2], Some("#FF8000")).unwrap();
    sh.set_send(&[4], -3.5).unwrap();
    sh.set_mix_invert(&[3], true).unwrap();
    sh.set_mix_level(&[1], -4.5).unwrap();
    sh.edit_mix(&[1], MixEdit::Pan(-0.3)).unwrap();
    sh.set_mix_mute(&[2], true).unwrap();
    sh.edit_mix(&[3], MixEdit::Pan(0.25)).unwrap();
    sh.set_mix_level(&[4], -10.0).unwrap();
    sh.move_lanes(&[3], Some(1)).unwrap();
    let mut s = Session::new(sh, None);
    s.add_take(take(1, 0, 96_000, false, &[(1, "Kick In"), (2, "Snare")]));
    s.add_take(take(
        2,
        96_000,
        48_000,
        true,
        &[
            (1, "Kick In"),
            (2, "Snare"),
            (3, "Vocal -Lead-"),
            (4, "Click"),
        ],
    ));
    s.add_take(take(
        3,
        144_000,
        24_000,
        false,
        &[(1, "Kick In"), (3, "Vocal -Lead-")],
    ));
    let start = Some(MarkerKind::SongStart);
    let end = Some(MarkerKind::SongEnd);
    marker(
        &mut s,
        1,
        12_000,
        "Song 1",
        start,
        Some(1),
        Some((128.0, [4, 4])),
    );
    marker(&mut s, 2, 0, "Program 5", None, None, None);
    marker(&mut s, 2, 24_000, "Song 1 end", end, Some(1), None);
    marker(
        &mut s,
        2,
        30_000,
        "Ballad",
        start,
        Some(2),
        Some((72.5, [6, 8])),
    );
    marker(&mut s, 3, 100, "Note & <x>", None, None, None);
    s
}

#[test]
fn a_whole_recording_places_every_take_at_its_sample() {
    let s = session();
    let p = DawProject::for_recording(&s, "Seattle", true);
    let names: Vec<&str> = p.tracks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Vocal \"Lead\"", "Kick In", "Snare", "Click"]);
    let kick: Vec<&DawItem> = p.tracks[1].items.iter().collect();
    let at: Vec<(u64, u64, &str)> = kick
        .iter()
        .map(|i| (i.position, i.length, i.path.as_str()))
        .collect();
    assert_eq!(
        at,
        [
            (0, 96_000, "../Audio/T001/Kick In_001.wav"),
            (96_000, 48_000, "../Audio/T002/Kick In_002.wav"),
            (144_000, 24_000, "../Audio/T003/Kick In_003.wav"),
        ]
    );
    assert_eq!(p.regions.len(), 1);
    assert_eq!((p.regions[0].start, p.regions[0].end), (12_000, 120_000));
    assert_eq!(
        p.tempo,
        [
            DawTempo {
                position: 0,
                bpm: 128.0,
                time_sig: [4, 4]
            },
            DawTempo {
                position: 12_000,
                bpm: 128.0,
                time_sig: [4, 4]
            },
            DawTempo {
                position: 126_000,
                bpm: 72.5,
                time_sig: [6, 8]
            },
        ]
    );
    let mixes: Vec<TrackMix> = p.tracks.iter().map(|t| t.mix).collect();
    assert_eq!(
        mixes,
        [
            mix(0.0, 0.25, false, true),
            mix(-4.5, -0.3, false, false),
            mix(0.0, 0.0, true, false),
            mix(-10.0, 0.0, false, false),
        ],
        "the base mix, never the send level"
    );
    assert!(
        p.tracks.iter().all(|t| t.sections.is_empty()),
        "section mixes off"
    );
    golden("recording.RPP", &p.to_rpp());
    golden("recording.project.xml", &p.to_dawproject_xml());
    golden("recording.metadata.xml", &p.metadata_xml());
}

#[test]
fn a_selection_across_a_splice_has_its_stems_at_zero() {
    let s = session();
    let stems = [
        (1, "Kick In_Song.wav".to_owned()),
        (2, "Snare_Song.wav".to_owned()),
        (3, "Vocal -Lead-_Song.wav".to_owned()),
    ];
    let p = DawProject::for_stems(&s, "Song", (90_000, 125_000), &stems, true);
    assert!(p
        .tracks
        .iter()
        .all(|t| t.items.len() == 1 && t.items[0].position == 0 && t.items[0].length == 35_000));
    // Program 5 at 96 000 and Song 1 end at 120 000; the region is clipped.
    let m: Vec<(u64, &str)> = p
        .markers
        .iter()
        .map(|m| (m.position, m.name.as_str()))
        .collect();
    assert_eq!(m, [(6_000, "Program 5"), (30_000, "Song 1 end")]);
    assert_eq!((p.regions[0].start, p.regions[0].end), (0, 30_000));
    // The tempo in effect at the start, and the Ballad's after the range:
    // not in it.
    assert_eq!(p.tempo.len(), 1);
    assert_eq!(p.tempo[0].bpm, 128.0);
    golden("stems.RPP", &p.to_rpp());
    golden("stems.project.xml", &p.to_dawproject_xml());
}

#[test]
fn no_tempo_means_120_and_the_first_tempo_applies_before_it() {
    let mut s = session();
    let ids: Vec<u32> = s.markers.iter().map(|m| m.id).collect();
    for id in &ids {
        s.set_marker_tempo(*id, None);
    }
    let p = DawProject::for_recording(&s, "x", true);
    assert_eq!(p.tempo.len(), 1);
    assert_eq!((p.tempo[0].bpm, p.tempo[0].time_sig), (120.0, [4, 4]));
    // Only the Ballad has a tempo: it applies from 0, then again at it.
    s.set_marker_tempo(ids[3], MarkerTempo::new(90.0, [3, 4]));
    let p = DawProject::for_recording(&s, "x", true);
    assert_eq!(p.tempo[0].bpm, 90.0);
    assert_eq!(p.tempo[0].time_sig, [3, 4]);
    assert_eq!(p.tempo[1].position, 126_000);
}

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("osmt-core-daw-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn projects_are_new_files_and_never_overwrite() {
    let dir = temp("write");
    let p = DawProject::for_recording(&session(), "Seattle", true);
    std::fs::write(dir.join("Seattle.RPP"), "mine").unwrap();
    let a = write_daw_project(&dir, "Seattle", DawFormat::Reaper, &p).unwrap();
    assert_eq!(a, dir.join("Seattle 2.RPP"));
    assert_eq!(
        std::fs::read_to_string(dir.join("Seattle.RPP")).unwrap(),
        "mine"
    );
    assert_eq!(std::fs::read_to_string(&a).unwrap(), p.to_rpp());
    let b = write_daw_project(&dir, "Seattle", DawFormat::Reaper, &p).unwrap();
    assert_eq!(b, dir.join("Seattle 3.RPP"));

    // The DAWproject zip holds the same XML as the golden files.
    let z = write_daw_project(&dir, "Sea:ttle", DawFormat::DawProject, &p).unwrap();
    assert_eq!(z, dir.join("Sea-ttle.dawproject"));
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&z).unwrap()).unwrap();
    for (name, want) in [
        ("project.xml", p.to_dawproject_xml()),
        ("metadata.xml", p.metadata_xml()),
    ] {
        let mut got = String::new();
        zip.by_name(name).unwrap().read_to_string(&mut got).unwrap();
        assert_eq!(got, want);
    }
    // Same project, same bytes.
    assert_eq!(
        p.render(DawFormat::DawProject).unwrap(),
        std::fs::read(&z).unwrap()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

fn mix(level_db: f64, pan: f64, mute: bool, invert: bool) -> TrackMix {
    TrackMix {
        level_db,
        pan,
        mute,
        invert,
    }
}

/// Section mixes on: "Song 1" (12 000) turns the Kick down and the Snare
/// on, "Ballad" (126 000) pans the Kick right and turns the Click off;
/// "Program 5" (96 000) has no snapshot. Vocal and Click take their base
/// mix from snapshots that do not list them.
fn with_sections() -> Session {
    let mut s = session();
    s.show.section_mixes = true;
    let id = |s: &Session, name: &str| s.markers.iter().find(|m| m.name == name).unwrap().id;
    let song1 = MixSnapshot::of_show(&s.show).edited(&s.show, &[1], MixEdit::Level(-12.0));
    let mut song1 = song1.edited(&s.show, &[2], MixEdit::Mute(false));
    song1.0.retain(|e| e.track_id <= 2);
    let mut ballad = song1.edited(&s.show, &[1], MixEdit::Pan(1.0));
    ballad.set(4, mix(MIX_OFF_DB, 0.0, false, false));
    let (a, b) = (id(&s, "Song 1"), id(&s, "Ballad"));
    assert!(s.set_marker_mix(a, Some(song1)));
    assert!(s.set_marker_mix(b, Some(ballad)));
    s
}

/// The `PT` lines of one envelope of the track named `track`.
fn points(rpp: &str, track: &str, env: &str) -> Vec<(String, String)> {
    let t = rpp
        .split("  <TRACK\n")
        .find(|t| t.starts_with(&format!("    NAME {track}\n")))
        .unwrap();
    let Some(e) = t.split(&format!("    <{env}\n")).nth(1) else {
        return Vec::new();
    };
    e.lines()
        .take_while(|l| *l != "    >")
        .filter_map(|l| l.trim().strip_prefix("PT "))
        .map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            assert_eq!(f[2], "1", "square points: {l}");
            (f[0].to_owned(), f[1].to_owned())
        })
        .collect()
}

fn pts(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn section_mixes_become_reaper_envelopes_on_the_marker_samples() {
    let s = with_sections();
    let p = DawProject::for_recording(&s, "Seattle", true);
    let rpp = p.to_rpp();
    // Song 1 at 12 000 = 0.25 s, Ballad at 126 000 = 2.625 s: exact.
    let at = |n: u64| (n as f64 / f64::from(RATE)).to_string();
    assert_eq!(at(12_000), "0.25");
    assert_eq!(at(126_000), "2.625");
    let kick_vol = points(&rpp, "\"Kick In\"", "VOLENV2");
    let g = |db: f64| 10f64.powf(db / 20.0).to_string();
    assert_eq!(
        kick_vol,
        pts(&[("0", &g(-4.5)), ("0.25", &g(-12.0)), ("2.625", &g(-12.0))])
    );
    // Reaper's pan envelope: +1 left, −1 right.
    assert_eq!(
        points(&rpp, "\"Kick In\"", "PANENV2"),
        pts(&[("0", "0.3"), ("0.25", "0.3"), ("2.625", "-1")])
    );
    assert_eq!(
        points(&rpp, "\"Snare\"", "MUTEENV"),
        pts(&[("0", "0"), ("0.25", "1"), ("2.625", "1")])
    );
    assert_eq!(
        points(&rpp, "\"Click\"", "VOLENV2"),
        pts(&[("0", &g(-10.0)), ("0.25", &g(-10.0)), ("2.625", "0")])
    );
    // Nothing changes on the Vocal: no envelopes, its base mix static.
    for env in ["VOLENV2", "PANENV2", "MUTEENV"] {
        assert!(points(&rpp, "'Vocal \"Lead\"'", env).is_empty());
    }
    golden("sections.RPP", &rpp);
    // DAWproject gets the base mix only.
    let base = DawProject::for_recording(&session(), "Seattle", true);
    assert_eq!(p.to_dawproject_xml(), base.to_dawproject_xml());

    // Section mixes off: the snapshots are stored but not exported.
    let mut off = s.clone();
    off.show.section_mixes = false;
    assert_eq!(
        DawProject::for_recording(&off, "Seattle", true).to_rpp(),
        base.to_rpp()
    );
}

#[test]
fn stems_start_with_the_section_mix_in_effect() {
    let s = with_sections();
    let stems = [
        (1, "Kick In_Song.wav".to_owned()),
        (2, "Snare_Song.wav".to_owned()),
    ];
    // Inside Song 1, up to just after the Ballad's marker.
    let p = DawProject::for_stems(&s, "Song", (90_000, 130_000), &stems, true);
    let kick = &p.tracks[0];
    assert_eq!(kick.name, "Kick In");
    assert_eq!(kick.mix, mix(-4.5, -0.3, false, false), "base mix");
    let sec: Vec<(u64, f64, f64)> = kick
        .sections
        .iter()
        .map(|(p, m)| (*p, m.level_db, m.pan))
        .collect();
    assert_eq!(sec, [(0, -12.0, -0.3), (36_000, -12.0, 1.0)]);
    let rpp = p.to_rpp();
    assert_eq!(
        points(&rpp, "\"Kick In\"", "PANENV2"),
        pts(&[("0", "0.3"), ("0.75", "-1")])
    );
    // The level is −12 dB in both sections: static, no envelope.
    assert!(points(&rpp, "\"Kick In\"", "VOLENV2").is_empty());
    assert!(rpp.contains(&format!("    VOLPAN {} 0 -1 -1 1", 10f64.powf(-0.6))));
    // The Snare is unmuted in both: no mute and no envelope.
    assert!(points(&rpp, "\"Snare\"", "MUTEENV").is_empty());
    assert!(!rpp.contains("MUTESOLO"));
    golden("stems-sections.RPP", &rpp);
}

#[test]
fn without_the_mix_tracks_are_flat() {
    let s = with_sections();
    let p = DawProject::for_recording(&s, "Seattle", false);
    assert!(p
        .tracks
        .iter()
        .all(|t| t.mix == TrackMix::default() && t.sections.is_empty()));
    let rpp = p.to_rpp();
    for no in ["ENV2", "MUTEENV", "MUTESOLO", "IPHASE"] {
        assert!(!rpp.contains(no), "{no}");
    }
    assert_eq!(rpp.matches("    VOLPAN 1 0 -1 -1 1\n").count(), 4);
    let xml = p.to_dawproject_xml();
    assert!(!xml.contains("Polarity"));
    assert_eq!(xml.matches("value=\"false\"/>").count(), 5);
    golden("recording-nomix.RPP", &rpp);
    golden("recording-nomix.project.xml", &xml);
    let stems = [(1, "Kick In_Song.wav".to_owned())];
    let p = DawProject::for_stems(&s, "Song", (90_000, 130_000), &stems, false);
    assert_eq!(p.tracks[0].mix, TrackMix::default());
    assert!(p.tracks[0].sections.is_empty());
}
