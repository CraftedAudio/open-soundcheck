// SPDX-License-Identifier: GPL-3.0-or-later

//! FR-37 golden files: a recording with splices, a printed play track,
//! colors, trims, polarity, lane order, markers, a song region and a tempo
//! map, written as a Reaper project and as DAWproject XML; and the project
//! for a selection export spanning a splice. Set `OSMT_BLESS=1` to rewrite
//! the golden files after a deliberate change (then check them by hand and
//! in the DAW).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Read;
use std::path::{Path, PathBuf};

use osmt_core::daw::{DawItem, DawTempo};
use osmt_core::{
    write_daw_project, DawFormat, DawProject, MarkerKind, MarkerSource, MarkerTempo, NewMarker,
    Session, ShowConfig, Take, TakeFile, TrackMode,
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
    })
    .unwrap();
}

/// Four tracks in lane order 3, 1, 2, 4 (4 a printed play track), three
/// takes (2 spliced, 3 a new run after a stop), markers with a song
/// region and two tempos.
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
    sh.set_trim(&[2], -3.5).unwrap();
    sh.set_trim(&[3], 6.0).unwrap();
    sh.set_invert(&[3], true).unwrap();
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
    let p = DawProject::for_recording(&s, "Seattle");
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
    let p = DawProject::for_stems(&s, "Song", (90_000, 125_000), &stems);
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
    let p = DawProject::for_recording(&s, "x");
    assert_eq!(p.tempo.len(), 1);
    assert_eq!((p.tempo[0].bpm, p.tempo[0].time_sig), (120.0, [4, 4]));
    // Only the Ballad has a tempo: it applies from 0, then again at it.
    s.set_marker_tempo(ids[3], MarkerTempo::new(90.0, [3, 4]));
    let p = DawProject::for_recording(&s, "x");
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
    let p = DawProject::for_recording(&session(), "Seattle");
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
