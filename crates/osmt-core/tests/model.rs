// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 3 acceptance tests: SPEC JSON examples, versioning, FR-22,
//! shared take numbers, never reusing take numbers or overwriting files.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use osmt_core::*;
use serde_json::{json, Value};

/// SPEC.md "Show config (.osmt, v1)", verbatim.
const SPEC_SHOW: &str = r#"{
  "format": "osmt-show",
  "version": 1,
  "name": "MyTour",
  "sample_rate": 48000,
  "sample_format": "pcm24",
  "tracks": [
    { "id": 1, "name": "Kick In",   "channel": 1,  "armed": true },
    { "id": 2, "name": "Kick Out",  "channel": 2,  "armed": true },
    { "id": 3, "name": "Snare Top", "channel": 5,  "armed": true },
    { "id": 4, "name": "Vocal 1",   "channel": 33, "armed": true }
  ],
  "last_recording_folder": "/path/to/Recordings/2026-12-05_Seattle"
}"#;

/// SPEC.md "Recording session (session.json, v1)", with the `"show"`
/// placeholder (`{ "...": "full copy..." }`) replaced by the show example.
fn spec_session() -> String {
    format!(
        r#"{{
  "format": "osmt-session",
  "version": 1,
  "show": {SPEC_SHOW},
  "device": {{ "host": "CoreAudio", "name": "Dante Virtual Soundcard", "channels": 64 }},
  "takes": [
    {{ "id": 1, "started_at": "2026-12-05T20:01:13Z", "start_sample": 0, "length_samples": 0,
      "folder": "Audio/T001", "spliced": false,
      "files": [ {{ "track_id": 1, "file": "Kick In_001.wav" }} ] }}
  ],
  "active_take": 1,
  "markers": [
    {{ "id": 1, "take": 1, "position_samples": 480000, "name": "Song 1" }}
  ]
}}"#
    )
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-core-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TestDir(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ------------------------------------------------------------- JSON examples

#[test]
fn spec_show_example_round_trips() {
    let show = ShowConfig::from_json(SPEC_SHOW).unwrap();
    assert_eq!(show.name, "MyTour");
    assert_eq!(show.sample_rate, 48_000);
    assert_eq!(show.sample_format, SampleFormat::Pcm24);
    assert_eq!(show.track_count(), 4);
    assert_eq!(show.tracks()[3].name, "Vocal 1");
    assert_eq!(show.tracks()[3].channel, 33);
    assert_eq!(
        show.last_recording_folder.as_deref(),
        Some(Path::new("/path/to/Recordings/2026-12-05_Seattle"))
    );

    // A v1 file is saved as v2 with nothing else changed.
    let out = show.to_json().unwrap();
    let mut a: Value = serde_json::from_str(SPEC_SHOW).unwrap();
    a["version"] = json!(2);
    let b: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(a, b, "serialized show must equal the SPEC example as v2");
    assert_eq!(ShowConfig::from_json(&out).unwrap(), show);
}

#[test]
fn spec_session_example_round_trips() {
    let json = spec_session();
    let s = Session::from_json(&json).unwrap();
    assert_eq!(s.show.name, "MyTour");
    assert_eq!(s.device.as_ref().unwrap().channels, 64);
    assert_eq!(s.takes[0].files[0].file, "Kick In_001.wav");
    assert_eq!(s.active_take, Some(1));
    assert_eq!(s.markers[0].position_samples, 480_000);
    assert_eq!(s.next_take_number(), 2);

    assert_eq!(
        s.markers[0].source,
        MarkerSource::Manual,
        "v1 markers are manual"
    );
    assert_eq!(s.markers[0].kind, None);

    // Saved as v2: versions raised, markers gain their source.
    let out = s.to_json().unwrap();
    let mut a: Value = serde_json::from_str(&json).unwrap();
    a["version"] = json!(2);
    a["show"]["version"] = json!(2);
    a["markers"][0]["source"] = json!("manual");
    let b: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(a, b, "serialized session must equal the SPEC example as v2");
    assert_eq!(Session::from_json(&out).unwrap(), s);
}

#[test]
fn optional_fields_are_omitted_and_defaulted() {
    let mut v: Value = serde_json::from_str(SPEC_SHOW).unwrap();
    v.as_object_mut().unwrap().remove("last_recording_folder");
    v["tracks"][0].as_object_mut().unwrap().remove("armed");
    let mut show = ShowConfig::from_json(&v.to_string()).unwrap();
    assert!(!show.tracks()[0].armed);
    assert_eq!(show.last_recording_folder, None);
    show.set_solo(2, true).unwrap();
    let out: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert_eq!(out["tracks"][1]["solo"], json!(true));
    assert!(out["tracks"][0].get("muted").is_none());
    assert!(out.get("last_recording_folder").is_none());
}

// ---------------------------------------------------------------- versioning

#[test]
fn newer_versions_and_wrong_formats_are_refused() {
    let mut v: Value = serde_json::from_str(SPEC_SHOW).unwrap();
    v["version"] = json!(3);
    assert!(matches!(
        ShowConfig::from_json(&v.to_string()),
        Err(CoreError::UnsupportedVersion {
            found: 3,
            supported: 2
        })
    ));
    v["version"] = json!(0);
    assert!(ShowConfig::from_json(&v.to_string()).is_err());
    v.as_object_mut().unwrap().remove("version");
    assert!(matches!(
        ShowConfig::from_json(&v.to_string()),
        Err(CoreError::MissingVersion)
    ));

    // A session opened as a show, and vice versa.
    assert!(matches!(
        ShowConfig::from_json(&spec_session()),
        Err(CoreError::WrongFormat {
            expected: "osmt-show",
            ..
        })
    ));
    assert!(matches!(
        Session::from_json(SPEC_SHOW),
        Err(CoreError::WrongFormat {
            expected: "osmt-session",
            ..
        })
    ));

    // A newer show snapshot inside a current session is refused too.
    let mut s: Value = serde_json::from_str(&spec_session()).unwrap();
    s["show"]["version"] = json!(9);
    assert!(matches!(
        Session::from_json(&s.to_string()),
        Err(CoreError::UnsupportedVersion { found: 9, .. })
    ));
    let mut s: Value = serde_json::from_str(&spec_session()).unwrap();
    s["version"] = json!(3);
    assert!(Session::from_json(&s.to_string()).is_err());
}

#[test]
fn invalid_shows_are_refused_and_empty_names_repaired() {
    let mut v: Value = serde_json::from_str(SPEC_SHOW).unwrap();
    v["tracks"][1]["name"] = json!("  ");
    let show = ShowConfig::from_json(&v.to_string()).unwrap();
    assert_eq!(show.tracks()[1].name, "Track-02");

    let mut bad = v.clone();
    bad["tracks"][1]["id"] = json!(1);
    assert!(matches!(
        ShowConfig::from_json(&bad.to_string()),
        Err(CoreError::InvalidTrackId(1))
    ));
    let mut bad = v.clone();
    bad["tracks"][1]["channel"] = json!(0);
    assert!(ShowConfig::from_json(&bad.to_string()).is_err());
    let mut bad = v.clone();
    bad["tracks"] = json!([]);
    assert!(matches!(
        ShowConfig::from_json(&bad.to_string()),
        Err(CoreError::InvalidTrackCount(0))
    ));
}

// ----------------------------------------------------------------- FR-22

#[test]
fn fr22_unavailable_tracks_skipped_and_channel_unchanged_after_save_load() {
    let dir = TestDir::new("fr22");
    let path = dir.path().join("MyTour.osmt");
    let mut show = ShowConfig::from_json(SPEC_SHOW).unwrap();

    // 32-channel device: Vocal 1 on ch 33 is unavailable.
    assert_eq!(show.available_count(32), 3);
    let rec: Vec<&str> = show
        .recordable_tracks(32)
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(rec, ["Kick In", "Kick Out", "Snare Top"]);
    assert!(show.set_armed(4, true, Some(32)).is_err());
    show.arm_all(Some(32));

    show.save(&path).unwrap();
    let loaded = ShowConfig::load(&path).unwrap();
    assert_eq!(loaded.track(4).unwrap().channel, 33);
    assert_eq!(loaded, show);
    // On a 64-channel device it works again.
    assert_eq!(loaded.available_count(64), 4);
    assert_eq!(loaded.recordable_tracks(64).len(), 4);
}

// ------------------------------------------------------------ takes / folders

fn armed(show: &mut ShowConfig, names: &[&str]) -> Vec<u32> {
    show.disarm_all();
    let ids: Vec<u32> = show
        .tracks()
        .iter()
        .filter(|t| names.contains(&t.name.as_str()))
        .map(|t| t.id)
        .collect();
    for id in &ids {
        show.set_armed(*id, true, Some(64)).unwrap();
    }
    ids
}

/// Allocates a take, creates its files like the engine would (create_new),
/// and records it in the session.
fn record_take(folder: &RecordingFolder, session: &mut Session, spliced: bool) -> Take {
    let ids: Vec<u32> = session
        .show
        .recordable_tracks(64)
        .iter()
        .map(|t| t.id)
        .collect();
    let alloc = folder.allocate_take(session, &ids).unwrap();
    for f in &alloc.files {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(alloc.path_of(f))
            .unwrap();
    }
    let take = alloc.into_take(rfc3339_utc(std::time::SystemTime::now()), 0, spliced);
    session.add_take(take.clone());
    folder.save_session(session).unwrap();
    take
}

fn file_names(take: &Take) -> Vec<&str> {
    let mut v: Vec<&str> = take.files.iter().map(|f| f.file.as_str()).collect();
    v.sort();
    v
}

#[test]
fn recording_folder_layout() {
    let dir = TestDir::new("layout");
    let root = dir.path().join("2026-12-05_Seattle");
    let folder = RecordingFolder::create(&root).unwrap();
    for sub in ["Audio", "Exports", "Peaks", "Recovery"] {
        assert!(root.join(sub).is_dir(), "{sub}");
    }
    let session = Session::new(ShowConfig::from_json(SPEC_SHOW).unwrap(), None);
    folder.save_session(&session).unwrap();
    assert!(root.join("session.json").is_file());
    assert!(matches!(
        RecordingFolder::create(&root),
        Err(CoreError::SessionExists(_))
    ));
    let reopened = RecordingFolder::open(&root).unwrap();
    assert_eq!(reopened.load_session().unwrap(), session);

    assert_eq!(folder.load_autosave().unwrap(), None);
    folder.save_autosave(&session).unwrap();
    assert!(root
        .join("Recovery")
        .join("session.autosave.json")
        .is_file());
    assert_eq!(folder.load_autosave().unwrap(), Some(session));
    // No temp files left behind by atomic saves.
    assert!(!root.join("session.json.tmp").exists());
}

#[test]
fn take_numbers_are_shared_by_newly_armed_tracks() {
    // SPEC example: Kick and Snare record takes 001 and 002; then Vocal and
    // Bass are armed too, and all four record take 003.
    let dir = TestDir::new("shared");
    let folder = RecordingFolder::create(dir.path().join("rec")).unwrap();
    let mut show = ShowConfig::new("x", 4).unwrap();
    show.rename_from_list("Kick\nSnare\nVocal\nBass");
    armed(&mut show, &["Kick", "Snare"]);
    let mut session = Session::new(show, None);

    let t1 = record_take(&folder, &mut session, false);
    let t2 = record_take(&folder, &mut session, true);
    assert_eq!((t1.id, t2.id), (1, 2));
    assert_eq!(file_names(&t1), ["Kick_001.wav", "Snare_001.wav"]);
    assert_eq!(file_names(&t2), ["Kick_002.wav", "Snare_002.wav"]);

    armed(&mut session.show, &["Kick", "Snare", "Vocal", "Bass"]);
    let t3 = record_take(&folder, &mut session, false);
    assert_eq!(t3.id, 3);
    assert_eq!(t3.folder, "Audio/T003");
    assert_eq!(
        file_names(&t3),
        [
            "Bass_003.wav",
            "Kick_003.wav",
            "Snare_003.wav",
            "Vocal_003.wav"
        ]
    );
    assert!(folder.take_dir(3).join("Vocal_003.wav").is_file());
    assert!(!folder.take_dir(1).join("Vocal_001.wav").exists());

    // Saved and reloaded, the session still continues at 004.
    let reloaded = folder.load_session().unwrap();
    assert_eq!(reloaded.next_take_number(), 4);
}

#[test]
fn take_numbers_never_reused_and_files_never_overwritten() {
    let dir = TestDir::new("reuse");
    let folder = RecordingFolder::create(dir.path().join("rec")).unwrap();
    let mut show = ShowConfig::new("x", 2).unwrap();
    show.rename_from_list("Vocal\nVocal");
    show.arm_all(None);
    let mut session = Session::new(show, None);

    let t1 = record_take(&folder, &mut session, false);
    assert_eq!(file_names(&t1), ["Vocal 2_001.wav", "Vocal_001.wav"]);
    record_take(&folder, &mut session, false);

    // Take 2's files are deleted outside the app: 2 is still never reused.
    std::fs::remove_dir_all(folder.take_dir(2)).unwrap();
    assert_eq!(record_take(&folder, &mut session, false).id, 3);

    // A take folder exists on disk that the session does not know about
    // (crash before save, or copied in): it is skipped, never written into.
    let stray = folder.take_dir(4);
    std::fs::create_dir(&stray).unwrap();
    std::fs::write(stray.join("Vocal_004.wav"), b"someone else's audio").unwrap();
    let t = record_take(&folder, &mut session, false);
    assert_eq!(t.id, 5);
    assert_eq!(
        std::fs::read(stray.join("Vocal_004.wav")).unwrap(),
        b"someone else's audio"
    );

    // Even an empty stray folder counts as used.
    std::fs::create_dir(folder.take_dir(6)).unwrap();
    assert_eq!(record_take(&folder, &mut session, false).id, 7);

    let ids: Vec<u32> = session.takes.iter().map(|t| t.id).collect();
    assert_eq!(ids, [1, 2, 3, 5, 7]);
}

#[test]
fn allocate_rejects_unknown_tracks() {
    let dir = TestDir::new("unknown");
    let folder = RecordingFolder::create(dir.path().join("rec")).unwrap();
    let session = Session::new(ShowConfig::new("x", 2).unwrap(), None);
    assert!(matches!(
        folder.allocate_take(&session, &[1, 9]),
        Err(CoreError::UnknownTrack(9))
    ));
    // Nothing was claimed.
    assert!(!folder.take_dir(1).exists());
}

// ------------------------------------------------- color and lanes (FR-25/26)

#[test]
fn color_and_lane_order_round_trip_through_save_load() {
    let dir = TestDir::new("lanes");
    let path = dir.path().join("MyTour.osmt");
    let mut show = ShowConfig::from_json(SPEC_SHOW).unwrap();
    show.set_color(&[1, 2], Some(PRESET_COLORS[0])).unwrap();
    show.move_lanes(&[4], Some(1)).unwrap(); // Vocal 1 first

    let v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert_eq!(v["tracks"][0]["color"], json!("#E5484D"));
    assert!(v["tracks"][2].get("color").is_none());
    assert_eq!(v["lane_order"], json!([4, 1, 2, 3]));

    show.save(&path).unwrap();
    let loaded = ShowConfig::load(&path).unwrap();
    assert_eq!(loaded, show);
    let lanes: Vec<&str> = loaded.lanes().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(lanes, ["Vocal 1", "Kick In", "Kick Out", "Snare Top"]);

    // Reset: the field disappears again, so the file matches the SPEC example
    // apart from the colors.
    let mut reset = loaded;
    reset.reset_lane_order();
    let v: Value = serde_json::from_str(&reset.to_json().unwrap()).unwrap();
    assert!(v.get("lane_order").is_none());
}

#[test]
fn reordering_lanes_never_changes_numbers_or_file_names() {
    let dir = TestDir::new("lanefiles");
    let folder = RecordingFolder::create(dir.path().join("rec")).unwrap();
    let mut show = ShowConfig::new("x", 4).unwrap();
    show.rename_from_list("Vocal\nKick\nVocal\nBass");
    show.arm_all(None);
    let before = osmt_core::naming::file_stems(&show);

    show.move_lanes(&[4, 3], Some(1)).unwrap();
    show.move_lanes(&[1], None).unwrap();
    assert_eq!(osmt_core::naming::file_stems(&show), before);
    let names: Vec<&str> = show.tracks().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Vocal", "Kick", "Vocal", "Bass"]);

    let mut session = Session::new(show, None);
    let take = record_take(&folder, &mut session, false);
    let mut files: Vec<(u32, &str)> = take
        .files
        .iter()
        .map(|f| (f.track_id, f.file.as_str()))
        .collect();
    files.sort();
    // Track 1 keeps "Vocal", track 3 keeps the suffix "Vocal 2".
    assert_eq!(
        files,
        [
            (1, "Vocal_001.wav"),
            (2, "Kick_001.wav"),
            (3, "Vocal 2_001.wav"),
            (4, "Bass_001.wav")
        ]
    );
}

#[test]
fn hand_edited_colors_and_lane_order_load_leniently() {
    let mut v: Value = serde_json::from_str(SPEC_SHOW).unwrap();
    v["tracks"][0]["color"] = json!("#ff8800");
    v["tracks"][1]["color"] = json!("orange"); // invalid: dropped
    v["lane_order"] = json!([3, 99, 3, 1]); // unknown and duplicate IDs
    let show = ShowConfig::from_json(&v.to_string()).unwrap();
    assert_eq!(show.track(1).unwrap().color.as_deref(), Some("#FF8800"));
    assert_eq!(show.track(2).unwrap().color, None);
    let lanes: Vec<u32> = show.lanes().iter().map(|t| t.id).collect();
    assert_eq!(lanes, [3, 1, 2, 4]);
}

// ------------------------------------------------------- v2 (FR-27, v0.3)

#[test]
fn v2_auto_markers_and_marker_sources_round_trip() {
    // The parts of the SPEC v2 examples implemented so far (Milestones 14, 15).
    let show_json = r#"{
  "format": "osmt-show",
  "version": 2,
  "name": "MyTour",
  "sample_rate": 48000,
  "sample_format": "pcm24",
  "tracks": [ { "id": 1, "name": "Kick In", "channel": 1, "armed": true } ],
  "auto_markers": { "enabled": false, "track_ids": null, "threshold_db": -50.0,
                    "silence_s": 10.0, "min_sound_s": 0.5, "mark_ends": true },
  "setlist": {
    "changeover_s": 30,
    "songs": [
      { "id": 1, "name": "Opener", "target_s": 245, "bpm": 128.0, "time_sig": [4, 4] },
      { "id": 2, "name": "Ballad", "target_s": 300, "auto_start": true }
    ]
  },
  "console": { "kind": "x32", "address": "192.168.1.50", "markers_on_scene_recall": false }
}"#;
    let show = ShowConfig::from_json(show_json).unwrap();
    assert_eq!(show.auto_markers, Some(AutoMarkerSettings::default()));
    let set = show.setlist.as_ref().unwrap();
    assert_eq!(set.changeover_s, 30);
    assert_eq!(set.songs[0].bpm, Some(128.0));
    assert_eq!(set.songs[1].time_signature(), [4, 4]);
    assert!(set.songs[1].auto_start && !set.songs[0].auto_start);
    assert_eq!(
        show.console,
        Some(ConsoleSettings {
            kind: ConsoleKind::X32,
            address: "192.168.1.50".into(),
            markers_on_scene_recall: false,
            midi_channel: None,
        })
    );
    let a: Value = serde_json::from_str(show_json).unwrap();
    let b: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert_eq!(a, b);

    let session_json = format!(
        r#"{{
  "format": "osmt-session",
  "version": 2,
  "show": {show_json},
  "takes": [
    {{ "id": 1, "started_at": "2026-12-05T20:01:13Z", "start_sample": 0, "length_samples": 0,
      "folder": "Audio/T001", "spliced": false, "files": [] }}
  ],
  "markers": [
    {{ "id": 1, "take": 1, "position_samples": 480000, "name": "Opener",
      "source": "go", "kind": "song_start", "song": 1 }},
    {{ "id": 2, "take": 1, "position_samples": 12240000, "name": "Opener end",
      "source": "auto", "kind": "song_end", "song": 1 }}
  ]
}}"#
    );
    let s = Session::from_json(&session_json).unwrap();
    assert_eq!(s.markers[0].source, MarkerSource::Go);
    assert_eq!(s.markers[0].kind, Some(MarkerKind::SongStart));
    assert_eq!(s.markers[1].kind, Some(MarkerKind::SongEnd));
    assert_eq!(s.markers[1].song, Some(1));
    assert_eq!(s.song_starts(), vec![(1, 480000)], "ends are not starts");
    let a: Value = serde_json::from_str(&session_json).unwrap();
    let b: Value = serde_json::from_str(&s.to_json().unwrap()).unwrap();
    assert_eq!(a, b);
}

#[test]
fn allen_heath_consoles_are_written_where_version_0_3_ignores_them() {
    let mut show = ShowConfig::new("A&H", 4).unwrap();
    show.console = Some(ConsoleSettings::new(ConsoleKind::Avantis, "10.0.0.9"));
    let v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    // 0.3 refuses unknown `console.kind` values; it ignores unknown keys.
    assert!(v.get("console").is_none(), "{v}");
    assert_eq!(
        v["allen_heath"],
        json!({ "kind": "avantis", "address": "10.0.0.9",
                            "markers_on_scene_recall": false, "midi_channel": 12 })
    );
    let back = ShowConfig::from_json(&show.to_json().unwrap()).unwrap();
    assert_eq!(back.console.as_ref().map(|c| c.midi_channel()), Some(12));
    assert_eq!(
        back.console.as_ref().map(|c| c.kind),
        Some(ConsoleKind::Avantis)
    );

    // The session's show snapshot is written the same way.
    let session = Session::new(show.clone(), None);
    let v: Value = serde_json::from_str(&session.to_json().unwrap()).unwrap();
    assert!(v["show"].get("console").is_none());
    assert_eq!(v["show"]["allen_heath"]["kind"], "avantis");

    // Older kinds stay under `console`, without a MIDI channel.
    let mut x32 = ShowConfig::new("Yamaha", 2).unwrap();
    x32.console = Some(ConsoleSettings {
        midi_channel: Some(5),
        ..ConsoleSettings::new(ConsoleKind::Yamaha, "10.0.0.2")
    });
    let v: Value = serde_json::from_str(&x32.to_json().unwrap()).unwrap();
    assert!(v.get("allen_heath").is_none());
    assert_eq!(
        v["console"],
        json!({ "kind": "yamaha", "address": "10.0.0.2",
                            "markers_on_scene_recall": false })
    );

    // `console` with an A&H kind (written by hand) loads too; a MIDI
    // channel out of range falls back to the default.
    let mut v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    let ah = v.as_object_mut().unwrap().remove("allen_heath").unwrap();
    v["console"] = ah;
    v["console"]["kind"] = "dlive".into();
    v["console"]["midi_channel"] = 40.into();
    let back = ShowConfig::from_json(&v.to_string()).unwrap();
    let c = back.console.unwrap();
    assert_eq!(
        (c.kind, c.midi_channel, c.midi_channel()),
        (ConsoleKind::DLive, None, 1)
    );
}

#[test]
fn v1_shows_have_auto_markers_off_and_bad_values_are_repaired() {
    let show = ShowConfig::from_json(SPEC_SHOW).unwrap();
    assert_eq!(show.auto_markers, None);
    assert!(!show.auto_marker_settings().enabled);
    let out: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert!(
        out.get("auto_markers").is_none(),
        "optional: omitted when unset"
    );

    // Hand-edited out-of-range values are brought into range, missing ones
    // take their defaults.
    let mut v: Value = serde_json::from_str(SPEC_SHOW).unwrap();
    v["auto_markers"] = json!({ "enabled": true, "silence_s": 0.1, "threshold_db": 20 });
    let show = ShowConfig::from_json(&v.to_string()).unwrap();
    let a = show.auto_marker_settings();
    assert!(a.enabled);
    assert_eq!(a.silence_s, 1.0);
    assert_eq!(a.threshold_db, -6.0);
    assert_eq!(a.min_sound_s, 0.5);
    assert!(a.mark_ends);
}

#[test]
fn v2_play_tracks_segments_and_show_folder_round_trip() {
    // The SPEC v2 example's play-track and click parts (Milestones 18, 19).
    let show_json = r#"{
  "format": "osmt-show",
  "version": 2,
  "name": "MyTour",
  "sample_rate": 48000,
  "sample_format": "pcm24",
  "tracks": [
    { "id": 1, "name": "Kick In", "channel": 1, "armed": true },
    { "id": 40, "name": "Stems L", "channel": 41, "armed": false, "mode": "play", "locked": true },
    { "id": 41, "name": "Click", "channel": 43, "armed": false, "mode": "play" }
  ],
  "setlist": { "changeover_s": 30, "songs": [ { "id": 1, "name": "Opener", "target_s": 245 } ] },
  "click": { "track_id": 41, "sound": "woodblock", "accent": true, "level_db": -6.0 },
  "segments": [
    { "id": 1, "track_id": 40, "file": "MyTour Media/Intro Stem.wav",
      "anchor": { "song": 1, "offset_s": 0.0 } },
    { "id": 2, "track_id": 40, "file": "MyTour Media/Walk-in.wav",
      "anchor": { "time_s": 0.0 } }
  ],
  "play_offset_ms": 12
}"#;
    let show = ShowConfig::from_json(show_json).unwrap();
    let stems = show.track(40).unwrap();
    assert!(stems.is_play() && stems.locked);
    assert_eq!(show.track(41).unwrap().mode, TrackMode::Play);
    assert!(!show.track(41).unwrap().locked);
    assert_eq!(show.track(1).unwrap().mode, TrackMode::Record);
    assert_eq!(show.segments().len(), 2);
    assert_eq!(
        show.segment(1).unwrap().anchor,
        Anchor::Tied {
            song: 1,
            offset_s: 0.0
        }
    );
    assert_eq!(
        show.segment(2).unwrap().anchor,
        Anchor::Fixed { time_s: 0.0 }
    );
    assert_eq!(show.play_offset_ms, 12);
    let click = show.click.as_ref().unwrap();
    assert_eq!(
        (click.track_id, click.sound, click.accent, click.level_db),
        (41, ClickSound::Woodblock, true, -6.0)
    );
    assert_eq!(show.click_problem(), None);
    let a: Value = serde_json::from_str(show_json).unwrap();
    let b: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert_eq!(a, b);

    // Older files and shows without play tracks write none of it.
    let plain = ShowConfig::new("X", 2).unwrap().to_json().unwrap();
    for key in [
        "mode",
        "locked",
        "segments",
        "play_offset_ms",
        "show_folder",
        "click",
    ] {
        assert!(!plain.contains(key), "{key} in {plain}");
    }

    let mut session = Session::new(show, None);
    session.show_folder = Some(ShowFolder {
        path: PathBuf::from("D:/Shows/MyTour"),
        relative: Some(PathBuf::from("../../Shows/MyTour")),
    });
    let back = Session::from_json(&session.to_json().unwrap()).unwrap();
    assert_eq!(back.show_folder, session.show_folder);
    assert_eq!(back, session);
}

#[test]
fn play_tracks_are_never_armed_and_locked_tracks_refuse_hand_edits() {
    let mut show = ShowConfig::new("S", 4).unwrap();
    show.set_mode(3, TrackMode::Play).unwrap();
    show.set_mode(4, TrackMode::Play).unwrap();
    show.arm_all(Some(64));
    let rec: Vec<u32> = show.recordable_tracks(64).iter().map(|t| t.id).collect();
    assert_eq!(rec, [1, 2], "play tracks are never recorded");
    assert!(matches!(
        show.set_armed(3, true, Some(64)),
        Err(CoreError::PlayTrack(3))
    ));
    // FR-22 for outputs: track 4 is on channel 4.
    let play: Vec<u32> = show.play_tracks(3).iter().map(|t| t.id).collect();
    assert_eq!(play, [3]);

    // Segments only on play tracks.
    assert!(matches!(
        show.add_segment(1, "M/a.wav", Anchor::Fixed { time_s: 0.0 }),
        Err(CoreError::NotPlayTrack(1))
    ));
    let a = show
        .add_segment(3, "M\\a.wav", Anchor::Fixed { time_s: 1.0 })
        .unwrap();
    assert_eq!(show.segment(a).unwrap().file, "M/a.wav");
    let b = show
        .add_segment(
            3,
            "M/b.wav",
            Anchor::Tied {
                song: 7,
                offset_s: 0.0,
            },
        )
        .unwrap();
    // A song not in the setlist: kept, unplaced.
    assert_eq!(
        show.unplaced(show.segment(b).unwrap()),
        Some(Unplaced::NoSong)
    );

    // Locked: no moves, re-ties, removals or new segments.
    show.set_locked(3, true).unwrap();
    for r in [
        show.set_anchor(a, Anchor::Fixed { time_s: 2.0 }),
        show.remove_segment(a),
        show.add_segment(3, "M/c.wav", Anchor::Fixed { time_s: 0.0 })
            .map(|_| ()),
        show.set_segment_track(a, 4),
    ] {
        assert!(matches!(r, Err(CoreError::TrackLocked(3))), "{r:?}");
    }
    assert_eq!(
        show.segment(a).unwrap().anchor,
        Anchor::Fixed { time_s: 1.0 }
    );
    show.set_locked(3, false).unwrap();
    show.set_anchor(a, Anchor::Fixed { time_s: 2.5 }).unwrap();
    assert!(matches!(
        show.set_locked(1, true),
        Err(CoreError::NotPlayTrack(1))
    ));

    // Back to record: its segments stay, unplaced.
    show.set_mode(3, TrackMode::Record).unwrap();
    assert_eq!(
        show.unplaced(show.segment(a).unwrap()),
        Some(Unplaced::NotPlayTrack)
    );
    assert_eq!(show.segments().len(), 2);
    // A hand-edited file: armed play track and NaN anchors are repaired.
    let mut v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    v["tracks"][3]["armed"] = json!(true);
    v["segments"][0]["anchor"] = json!({ "time_s": -4.0 });
    v["segments"][1]["id"] = v["segments"][0]["id"].clone();
    let s = ShowConfig::from_json(&v.to_string()).unwrap();
    assert!(!s.track(4).unwrap().armed);
    assert_eq!(s.segments()[0].anchor, Anchor::Fixed { time_s: 0.0 });
    assert_ne!(s.segments()[0].id, s.segments()[1].id);
}

#[test]
fn segments_are_placed_from_runs_and_song_starts() {
    let mut show = ShowConfig::new("S", 2).unwrap();
    show.sample_rate = 1000;
    show.set_mode(2, TrackMode::Play).unwrap();
    let mut setlist = Setlist::default();
    let song = setlist.add("Opener");
    show.setlist = Some(setlist);
    show.add_segment(2, "M/walk.wav", Anchor::Fixed { time_s: 1.0 })
        .unwrap();
    show.add_segment(
        2,
        "M/stem.wav",
        Anchor::Tied {
            song,
            offset_s: 0.5,
        },
    )
    .unwrap();
    let mut s = Session::new(show, None);
    let take = |id, start, len, spliced| Take {
        id,
        name: None,
        started_at: String::new(),
        start_sample: start,
        length_samples: len,
        folder: naming::take_folder_name(id),
        spliced,
        pre_roll_samples: 0,
        files: Vec::new(),
    };
    // Record (take 1), splice (take 2), stop; Record again (take 3).
    s.takes = vec![
        take(1, 0, 3000, false),
        take(2, 3000, 2000, true),
        take(3, 5000, 4000, false),
    ];
    assert_eq!(s.run_starts(), [Run::at(0), Run::at(5000)]);
    s.add_marker_with(NewMarker {
        take: 2,
        position_samples: 500,
        name: "Opener".into(),
        source: MarkerSource::Go,
        kind: Some(MarkerKind::SongStart),
        song: Some(song),
        tempo: None,
        via: None,
        mix: None,
    })
    .unwrap();
    let p: Vec<_> = s
        .placements(8)
        .into_iter()
        .map(|p| (p.file, p.at, p.end))
        .collect();
    assert_eq!(
        p,
        [
            ("M/walk.wav".to_owned(), 1000, Some(5000)),
            ("M/stem.wav".to_owned(), 4000, Some(5000)),
            ("M/walk.wav".to_owned(), 6000, None),
        ]
    );
    // The play track above the device's outputs: nothing plays (FR-22).
    assert!(s.placements(1).is_empty());
    // FR-35: take 3 was pre-rolled by 1000 samples; its fixed segment
    // counts from the Record press.
    s.takes[2].pre_roll_samples = 1000;
    assert_eq!(
        s.run_starts()[1],
        Run {
            start: 5000,
            pressed: 6000
        }
    );
    let walk: Vec<u64> = s
        .placements(8)
        .into_iter()
        .filter(|p| p.file == "M/walk.wav")
        .map(|p| p.at)
        .collect();
    assert_eq!(walk, [1000, 7000]);
}

#[test]
fn show_folder_is_found_by_path_or_relative_to_the_recording() {
    let root = std::env::temp_dir().join(format!("osmt-showfolder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let shows = root.join("Shows").join("MyTour");
    let rec = root.join("Rec").join("2026-12-05");
    std::fs::create_dir_all(&shows).unwrap();
    std::fs::create_dir_all(&rec).unwrap();
    let f = ShowFolder::new(&shows, &rec);
    assert_eq!(f.relative.as_deref(), Some(Path::new("../../Shows/MyTour")));
    assert_eq!(f.resolve(&rec).as_deref(), Some(shows.as_path()));
    // Moved together to another disk: the absolute path is gone, the
    // relative one still works.
    let moved = ShowFolder {
        path: root.join("gone"),
        relative: f.relative.clone(),
    };
    assert!(moved.resolve(&rec).is_some());
    assert!(moved.resolve(&root).is_none());
    let _ = std::fs::remove_dir_all(&root);
}

// ------------------------------------------------------- backup (FR-32)

#[test]
fn backup_folder_is_prepared_beside_and_checked() {
    let dir = TestDir::new("backup");
    let main = RecordingFolder::create(dir.0.join("main").join("Riverside")).unwrap();
    let root = dir.0.join("backup");

    // New: created with the same name, every take number free.
    let b = main.prepare_backup(&root).unwrap();
    assert_eq!(b.folder.root(), root.join("Riverside"));
    assert!(b.folder.audio_dir().is_dir());
    assert_eq!(b.min_take, 1);

    // Take folders already there (copy, crash) push the start up.
    std::fs::create_dir_all(b.folder.take_dir(7)).unwrap();
    assert_eq!(main.prepare_backup(&root).unwrap().min_take, 8);

    // A take folder is claimed once; a second claim never reuses it.
    let d = b.folder.claim_take_dir(8).unwrap();
    assert!(d.is_dir());
    assert!(matches!(
        b.folder.claim_take_dir(8),
        Err(CoreError::BackupTakeExists(_))
    ));

    // Its own session (a backup of this folder) counts too.
    let mut session = Session::new(ShowConfig::new("s", 2).unwrap(), None);
    let alloc = main.allocate_take_from(&session, &[1], 12).unwrap();
    assert_eq!(alloc.number, 12, "never below the minimum");
    session.add_take(alloc.into_take("2026-12-05T20:00:00Z".into(), 0, false));
    main.save_session(&session).unwrap();
    let mut copy = session.clone();
    copy.backup = Some(BackupLink {
        path: None,
        of: Some(std::path::absolute(main.root()).unwrap()),
    });
    b.folder.save_session(&copy).unwrap();
    assert_eq!(main.prepare_backup(&root).unwrap().min_take, 13);
    // The link round-trips and is optional.
    let loaded = b.folder.load_session().unwrap();
    assert_eq!(loaded.backup, copy.backup);
    let v: Value = serde_json::to_value(&session).unwrap();
    assert!(v.get("backup").is_none(), "omitted when unset");
}

#[test]
fn backup_refuses_a_different_recording_or_its_own_folder() {
    let dir = TestDir::new("backup-refuse");
    let main = RecordingFolder::create(dir.0.join("Show")).unwrap();
    // Another recording with the same folder name on the backup drive.
    let other = RecordingFolder::create(dir.0.join("backup").join("Show")).unwrap();
    let mut s = Session::new(ShowConfig::new("other", 1).unwrap(), None);
    let alloc = other.allocate_take(&s, &[1]).unwrap();
    s.add_take(alloc.into_take("2025-01-01T00:00:00Z".into(), 0, false));
    other.save_session(&s).unwrap();
    assert!(matches!(
        main.prepare_backup(&dir.0.join("backup")),
        Err(CoreError::BackupMismatch(_))
    ));
    // Same first take (a backup made before the link existed): accepted.
    main.save_session(&s).unwrap();
    assert_eq!(
        main.prepare_backup(&dir.0.join("backup")).unwrap().min_take,
        2
    );
    // The backup cannot be the recording folder itself or inside it.
    assert!(matches!(
        main.prepare_backup(main.root()),
        Err(CoreError::BackupInsideRecording(_))
    ));
    assert!(matches!(
        main.prepare_backup(&main.root().join("Audio")),
        Err(CoreError::BackupInsideRecording(_))
    ));
}

#[test]
fn print_is_optional_for_play_tracks_only_and_round_trips() {
    // A v0.3 show (no `print`) loads and saves unchanged (FR-33).
    let v03 = r#"{
  "format": "osmt-show",
  "version": 2,
  "name": "MyTour",
  "sample_rate": 48000,
  "sample_format": "pcm24",
  "tracks": [
    { "id": 1, "name": "Kick In", "channel": 1, "armed": true },
    { "id": 2, "name": "Click", "channel": 3, "armed": false, "mode": "play" }
  ]
}"#;
    let mut show = ShowConfig::from_json(v03).unwrap();
    assert!(!show.track(2).unwrap().print);
    let saved = show.to_json().unwrap();
    assert!(!saved.contains("print"), "{saved}");
    let a: Value = serde_json::from_str(v03).unwrap();
    let b: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(a, b);

    // Only play tracks print.
    assert!(matches!(
        show.set_print(1, true),
        Err(CoreError::NotPlayTrack(1))
    ));
    show.set_print(2, true).unwrap();
    assert_eq!(
        show.printed_tracks(8)
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        [2]
    );
    // Unavailable on a 2-output device (FR-22): not printed.
    assert!(show.printed_tracks(2).is_empty());

    let back = ShowConfig::from_json(&show.to_json().unwrap()).unwrap();
    assert!(back.track(2).unwrap().print);
    let v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert_eq!(v["tracks"][1]["print"], json!(true));
    assert!(v["tracks"][0].get("print").is_none());

    // Back to a record track: print is cleared.
    show.set_mode(2, TrackMode::Record).unwrap();
    assert!(!show.track(2).unwrap().print);
}

#[test]
fn mix_and_send_are_optional_clamped_and_round_trip() {
    // FR-34/FR-38: a v0.4 show (no trims, no mix) loads and saves unchanged.
    let v04 = r#"{
  "format": "osmt-show",
  "version": 2,
  "name": "MyTour",
  "sample_rate": 48000,
  "sample_format": "pcm24",
  "tracks": [
    { "id": 1, "name": "Kick In", "channel": 1, "armed": true },
    { "id": 2, "name": "Snare Top", "channel": 5, "armed": true },
    { "id": 3, "name": "Click", "channel": 9, "armed": false, "mode": "play" }
  ]
}"#;
    let mut show = ShowConfig::from_json(v04).unwrap();
    let t1 = show.track(1).unwrap();
    assert_eq!(t1.send_db, 0.0);
    assert!(t1.mix.is_default());
    assert_eq!(t1.output_gain(), 1.0);
    assert_eq!(show.stereo_mix().master_db, 0.0);
    let a: Value = serde_json::from_str(v04).unwrap();
    let b: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert_eq!(a, b);

    // Mix for a group; clamped and rounded.
    show.set_mix_level(&[1, 2], -3.54).unwrap();
    assert_eq!(show.track(1).unwrap().mix.level_db, -3.5);
    show.set_mix_level(&[2], 40.0).unwrap();
    assert_eq!(show.track(2).unwrap().mix.level_db, MAX_MIX_DB);
    show.set_mix_level(&[2], f64::NAN).unwrap();
    assert_eq!(show.track(2).unwrap().mix.level_db, 0.0);
    // A group move keeps the offset until a fader reaches its end.
    show.move_mix_level(&[1, 2], 5.0).unwrap();
    assert_eq!(show.track(1).unwrap().mix.level_db, 1.5);
    assert_eq!(show.track(2).unwrap().mix.level_db, 5.0);
    show.move_mix_level(&[1, 2], 6.0).unwrap();
    assert_eq!(show.track(1).unwrap().mix.level_db, 7.5);
    assert_eq!(show.track(2).unwrap().mix.level_db, MAX_MIX_DB);
    show.move_mix_level(&[1], -200.0).unwrap();
    assert!(show.track(1).unwrap().mix.is_off());
    show.set_mix_level(&[1], -3.5).unwrap();
    show.set_pan(&[2], -1.7).unwrap();
    assert_eq!(show.track(2).unwrap().mix.pan, -1.0);
    show.set_pan(&[2], 0.254).unwrap();
    assert_eq!(show.track(2).unwrap().mix.pan, 0.25);
    show.set_mix_mute(&[2], true).unwrap();
    show.set_mix_invert(&[2], true).unwrap();
    assert!(matches!(
        show.set_mix_level(&[1, 99], 1.0),
        Err(CoreError::UnknownTrack(99))
    ));
    assert!(matches!(
        show.set_pan(&[99], 1.0),
        Err(CoreError::UnknownTrack(99))
    ));
    assert_eq!(show.track(1).unwrap().mix.level_db, -3.5, "nothing changed");
    show.set_master_db(-120.0);
    assert_eq!(show.stereo_mix().master_db, MIX_OFF_DB);
    show.set_master_db(-6.04);

    // The send level is only on play tracks; the mix never changes the
    // device outputs (record tracks at unity whatever their mix).
    show.set_send(&[1, 3], -6.0).unwrap();
    assert_eq!(
        show.track(1).unwrap().send_db,
        0.0,
        "record tracks have no send"
    );
    assert_eq!(show.track(3).unwrap().send_db, -6.0);
    assert_eq!(show.track(1).unwrap().output_gain(), 1.0);
    assert_eq!(show.track(2).unwrap().output_gain(), 1.0);
    assert!((show.track(3).unwrap().output_gain() - 10f32.powf(-0.3)).abs() < 1e-6);
    show.set_send(&[3], 40.0).unwrap();
    assert_eq!(show.track(3).unwrap().send_db, MAX_SEND_DB);
    show.set_send(&[3], -6.0).unwrap();
    show.set_mix_level(&[3], -20.0).unwrap();
    assert!((show.track(3).unwrap().output_gain() - 10f32.powf(-0.3)).abs() < 1e-6);

    // Saved as optional fields, as in SPEC; the send as `trim_db`.
    let json = show.to_json().unwrap();
    let v: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["tracks"][0]["mix"], json!({ "level_db": -3.5 }));
    assert!(v["tracks"][0].get("trim_db").is_none());
    assert_eq!(
        v["tracks"][1]["mix"],
        json!({ "level_db": 10.0, "pan": 0.25, "mute": true, "invert": true })
    );
    assert!(
        v["tracks"][1].get("invert").is_none(),
        "invert is never written"
    );
    assert_eq!(v["tracks"][2]["trim_db"], json!(-6.0));
    assert_eq!(v["stereo_mix"], json!({ "master_db": -6.0 }));
    assert_eq!(ShowConfig::from_json(&json).unwrap(), show);

    // Hand-edited values are clamped on load.
    let wild = json
        .replace("\"level_db\": -3.5", "\"level_db\": -999.0")
        .replace("\"pan\": 0.25", "\"pan\": 3.0")
        .replace("\"trim_db\": -6.0", "\"trim_db\": -99.0");
    let w = ShowConfig::from_json(&wild).unwrap();
    assert_eq!(w.track(1).unwrap().mix.level_db, MIX_OFF_DB);
    assert_eq!(w.track(2).unwrap().mix.pan, 1.0);
    assert_eq!(w.track(3).unwrap().send_db, MIN_SEND_DB);

    // Back to a record track: the send level is dropped.
    show.set_mode(3, TrackMode::Record).unwrap();
    assert_eq!(show.track(3).unwrap().send_db, 0.0);
    assert_eq!(show.track(3).unwrap().output_gain(), 1.0);
}

#[test]
fn v05_trims_and_polarity_migrate_to_send_and_mix() {
    // FR-34 v0.6: a record track's trim is dropped, a play track's trim is
    // its send level, and every `invert` becomes the mix polarity.
    let v05 = r#"{
  "format": "osmt-show",
  "version": 2,
  "name": "MyTour",
  "sample_rate": 48000,
  "sample_format": "pcm24",
  "tracks": [
    { "id": 1, "name": "Kick In", "channel": 1, "armed": true, "trim_db": -6.0, "invert": true },
    { "id": 2, "name": "Snare Top", "channel": 5, "trim_db": 3.0 },
    { "id": 3, "name": "Keys", "channel": 9, "mode": "play", "trim_db": -4.5, "invert": true }
  ]
}"#;
    let show = ShowConfig::from_json(v05).unwrap();
    let t = |id| show.track(id).unwrap();
    assert_eq!(t(1).send_db, 0.0);
    assert!(t(1).mix.invert);
    assert_eq!(t(1).mix.level_db, 0.0, "a trim is not a mix level");
    assert_eq!(t(1).output_gain(), 1.0);
    assert_eq!(t(2).send_db, 0.0);
    assert!(!t(2).mix.invert);
    assert_eq!(t(3).send_db, -4.5);
    assert!(t(3).mix.invert);
    assert!(
        t(3).output_gain() > 0.0,
        "no polarity on the device outputs"
    );

    let v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert_eq!(
        v["tracks"][0],
        json!({ "id": 1, "name": "Kick In", "channel": 1, "armed": true, "mix": { "invert": true } })
    );
    assert!(v["tracks"][1].get("trim_db").is_none());
    assert_eq!(v["tracks"][2]["trim_db"], json!(-4.5));
    assert!(v["tracks"][2].get("invert").is_none());

    // The same happens to the show snapshot in a session.
    let mut s = Session::new(ShowConfig::new("T", 1).unwrap(), None);
    s.show = ShowConfig::from_json(v05).unwrap();
    let mut sv: Value = serde_json::from_str(&s.to_json().unwrap()).unwrap();
    sv["show"]["tracks"][0]["trim_db"] = json!(-6.0);
    sv["show"]["tracks"][0]["invert"] = json!(true);
    let s = Session::from_json(&sv.to_string()).unwrap();
    assert_eq!(s.show.track(1).unwrap().send_db, 0.0);
    assert!(s.show.track(1).unwrap().mix.invert);
}

/// What 0.5.0 reads from a track (its `Track` fields, FR-34 v0.5), to show
/// a v0.6 show loads there and sends the same levels: 0.5 has no
/// `deny_unknown_fields`, so `mix` and `stereo_mix` are ignored.
#[derive(serde::Deserialize)]
struct V05Track {
    id: u32,
    #[serde(default)]
    trim_db: f64,
    #[serde(default)]
    invert: bool,
}

#[derive(serde::Deserialize)]
struct V05Show {
    tracks: Vec<V05Track>,
}

#[test]
fn v06_show_loads_in_v05_with_the_same_device_levels() {
    let mut show = ShowConfig::new("T", 3).unwrap();
    show.set_mode(3, TrackMode::Play).unwrap();
    show.set_send(&[3], -4.5).unwrap();
    show.set_mix_level(&[1, 2, 3], -12.0).unwrap();
    show.set_pan(&[1], -0.5).unwrap();
    show.set_mix_mute(&[2], true).unwrap();
    show.set_mix_invert(&[1, 3], true).unwrap();
    show.set_master_db(-3.0);
    let old: V05Show = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    for t in old.tracks {
        // 0.5's gain on the device output: 10^(trim/20), negated if inverted.
        let g05 = 10f32.powf(t.trim_db as f32 / 20.0) * if t.invert { -1.0 } else { 1.0 };
        let g06 = show.track(t.id).unwrap().output_gain();
        assert!((g05 - g06).abs() < 1e-6, "track {}: {g05} vs {g06}", t.id);
    }
}

#[test]
fn marker_tempos_round_trip_are_repaired_and_start_sections() {
    let mut s = Session::new(ShowConfig::new("T", 2).unwrap(), None);
    let take = |id: u32, start: u64, len: u64| Take {
        id,
        name: None,
        started_at: "2026-12-06T20:00:00Z".into(),
        start_sample: start,
        length_samples: len,
        folder: format!("Audio/T{id:03}"),
        spliced: id > 1,
        pre_roll_samples: 0,
        files: Vec::new(),
    };
    s.takes = vec![take(1, 0, 1000), take(2, 1000, 1000)];
    let opener = s
        .add_marker_with(NewMarker {
            take: 1,
            position_samples: 100,
            name: "Opener".into(),
            source: MarkerSource::Go,
            kind: Some(MarkerKind::SongStart),
            song: Some(1),
            tempo: MarkerTempo::new(128.0, [4, 4]),
            via: None,
            mix: None,
        })
        .unwrap();
    let bridge = s.add_marker(1, 600, "Bridge").unwrap();
    let late = s.add_marker(2, 0, "Marker 3").unwrap();

    // Sections (FR-30): the latest marker at or before the position.
    assert_eq!(s.section_at(50), None);
    assert_eq!(s.section_at(100).unwrap().id, opener);
    assert_eq!(s.section_at(599).unwrap().id, opener);
    assert_eq!(s.section_at(999).unwrap().id, bridge);
    assert_eq!(s.section_at(5000).unwrap().id, late);

    // Set, refuse out of range, clear; a bad time signature becomes 4/4.
    assert!(s.set_marker_tempo(
        bridge,
        Some(MarkerTempo {
            bpm: 124.0,
            time_sig: [7, 3]
        })
    ));
    assert_eq!(s.markers[1].tempo(), MarkerTempo::new(124.0, [4, 4]));
    assert!(!s.set_marker_tempo(
        bridge,
        Some(MarkerTempo {
            bpm: 1000.0,
            time_sig: [4, 4]
        })
    ));
    assert!(!s.set_marker_tempo(99, MarkerTempo::new(120.0, [3, 4])));
    assert!(s.set_marker_tempo(late, MarkerTempo::new(90.0, [6, 8])));
    assert!(s.set_marker_tempo(late, None));
    assert_eq!(s.markers[2].tempo(), None);

    // JSON as in SPEC: optional `bpm` and `time_sig`, absent when unset.
    let json = s.to_json().unwrap();
    let v: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["markers"][0]["bpm"], json!(128.0));
    assert_eq!(v["markers"][0]["time_sig"], json!([4, 4]));
    assert!(v["markers"][2].get("bpm").is_none());
    assert!(v["markers"][2].get("time_sig").is_none());
    assert_eq!(Session::from_json(&json).unwrap(), s);

    // Hand-edited: an out-of-range BPM is dropped with its signature; a
    // signature alone is dropped; a missing signature is 4/4.
    let mut v = v;
    v["markers"][0]["bpm"] = json!(9000.0);
    v["markers"][1].as_object_mut().unwrap().remove("time_sig");
    v["markers"][2]["time_sig"] = json!([3, 4]);
    let back = Session::from_json(&v.to_string()).unwrap();
    assert_eq!(back.markers[0].tempo(), None);
    assert_eq!(back.markers[0].time_sig, None);
    assert_eq!(back.markers[1].tempo(), MarkerTempo::new(124.0, [4, 4]));
    assert_eq!(back.markers[1].time_sig, Some([4, 4]));
    assert_eq!(back.markers[2].time_sig, None);
}

#[test]
fn pre_roll_is_optional_clamped_and_round_trips() {
    // FR-35: a new show pre-rolls 30 s; omitted (an older show) or off
    // means off and is not written; 1 to 60 s when on.
    let mut show = ShowConfig::new("T", 4).unwrap();
    assert_eq!(show.pre_roll_s, Some(30.0));
    assert_eq!(DEFAULT_PRE_ROLL_S, 30.0);
    let v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert_eq!(v["pre_roll_s"], json!(30.0));
    let mut v = v;
    v.as_object_mut().unwrap().remove("pre_roll_s");
    assert_eq!(
        ShowConfig::from_json(&v.to_string()).unwrap().pre_roll_s,
        None
    );
    show.set_pre_roll(None);
    let v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert!(v.get("pre_roll_s").is_none());
    show.set_pre_roll(Some(DEFAULT_PRE_ROLL_S));
    assert_eq!(show.pre_roll_s, Some(30.0));
    show.set_pre_roll(Some(0.2));
    assert_eq!(show.pre_roll_s, Some(MIN_PRE_ROLL_S));
    show.set_pre_roll(Some(500.0));
    assert_eq!(show.pre_roll_s, Some(MAX_PRE_ROLL_S));
    show.set_pre_roll(Some(f64::INFINITY));
    assert_eq!(show.pre_roll_s, None);
    show.set_pre_roll(Some(12.34));
    let json = show.to_json().unwrap();
    let v: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["pre_roll_s"], json!(12.3));
    assert_eq!(ShowConfig::from_json(&json).unwrap(), show);
    let wild = json.replace("12.3", "99.5");
    assert_eq!(ShowConfig::from_json(&wild).unwrap().pre_roll_s, Some(60.0));

    // What the pre-roll keeps: available record tracks, armed or not.
    show.set_channel(2, 7).unwrap();
    show.set_channel(3, 1).unwrap();
    show.set_mode(4, TrackMode::Play).unwrap();
    assert_eq!(show.pre_roll_channels(8), [0, 6]);
    assert_eq!(show.pre_roll_channels(4), [0]);

    // A take's pre_roll_samples is optional too.
    let mut s = Session::new(show, None);
    s.add_take(Take {
        id: 1,
        name: None,
        started_at: String::new(),
        start_sample: 0,
        length_samples: 96_000,
        folder: naming::take_folder_name(1),
        spliced: false,
        pre_roll_samples: 48_000,
        files: Vec::new(),
    });
    let json = s.to_json().unwrap();
    let v: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["takes"][0]["pre_roll_samples"], json!(48_000));
    assert_eq!(Session::from_json(&json).unwrap(), s);
    s.takes[0].pre_roll_samples = 0;
    let v: Value = serde_json::from_str(&s.to_json().unwrap()).unwrap();
    assert!(v["takes"][0].get("pre_roll_samples").is_none());
}

#[test]
fn midi_markers_keep_a_known_source_and_an_optional_via() {
    // FR-36: "source": "remote" (or "go") plus "via": "midi"; an unknown
    // via is dropped instead of refusing the session.
    let mut s = Session::new(ShowConfig::new("T", 2).unwrap(), None);
    s.add_take(Take {
        id: 1,
        name: None,
        started_at: String::new(),
        start_sample: 0,
        length_samples: 48_000,
        folder: naming::take_folder_name(1),
        spliced: false,
        pre_roll_samples: 0,
        files: Vec::new(),
    });
    for (name, source, via) in [
        ("Program 5", MarkerSource::Remote, Some(MarkerVia::Midi)),
        ("Phone", MarkerSource::Remote, None),
    ] {
        s.add_marker_with(NewMarker {
            take: 1,
            position_samples: 10,
            name: name.into(),
            source,
            kind: None,
            song: None,
            tempo: None,
            via,
            mix: None,
        })
        .unwrap();
    }
    let json = s.to_json().unwrap();
    let v: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["markers"][0]["source"], json!("remote"));
    assert_eq!(v["markers"][0]["via"], json!("midi"));
    assert!(v["markers"][1].get("via").is_none());
    assert_eq!(Session::from_json(&json).unwrap(), s);
    let future = json.replace("\"midi\"", "\"osc-bridge\"");
    let loaded = Session::from_json(&future).unwrap();
    assert_eq!(loaded.markers[0].via, None);
    assert_eq!(loaded.markers[0].name, "Program 5");
}

// ---------------------------------------------------------- v0.6 sections

fn entry(track_id: u32, level_db: f64, pan: f64) -> MixEntry {
    MixEntry {
        track_id,
        mix: TrackMix {
            level_db,
            pan,
            ..TrackMix::default()
        },
    }
}

#[test]
fn section_mixes_have_the_spec_json_form_and_round_trip() {
    let mut show = ShowConfig::new("T", 2).unwrap();
    let v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert!(v.get("section_mixes").is_none(), "omitted while off");
    show.section_mixes = true;
    let mut l = Setlist::default();
    let a = l.add("Opener");
    l.add("Ballad");
    l.songs[0].mix = Some(MixSnapshot(vec![entry(1, -6.0, -0.3)]));
    show.setlist = Some(l);
    let v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    assert_eq!(v["section_mixes"], json!(true));
    // FR-40: `{ "track_id", "level_db", "pan", "mute", "invert" }`, each
    // value field omitted at its default.
    assert_eq!(
        v["setlist"]["songs"][0]["mix"],
        json!([{ "track_id": 1, "level_db": -6.0, "pan": -0.3 }])
    );
    assert!(v["setlist"]["songs"][1].get("mix").is_none());
    let back = ShowConfig::from_json(&show.to_json().unwrap()).unwrap();
    assert_eq!(back, show);
    assert_eq!(
        back.setlist.as_ref().unwrap().song(a).unwrap().mix,
        show.setlist.as_ref().unwrap().songs[0].mix
    );

    // The SPEC's full form loads too; a hand-edited one is repaired.
    let mut v = v;
    v["setlist"]["songs"][1]["mix"] = json!([
        { "track_id": 1, "level_db": -6.0, "pan": -0.3, "mute": false, "invert": false },
        { "track_id": 2, "level_db": 40.0, "pan": -7, "mute": true, "invert": true },
        { "track_id": 2, "level_db": 0.0 },
        { "track_id": 9, "level_db": -1.0 }
    ]);
    let s = ShowConfig::from_json(&v.to_string()).unwrap();
    let m = s.setlist.unwrap().songs[1].mix.clone().unwrap();
    assert_eq!(m.0.len(), 3, "the repeated track 2 keeps its first entry");
    assert_eq!(m.get(1).unwrap(), entry(1, -6.0, -0.3).mix);
    let t2 = m.get(2).unwrap();
    assert_eq!(
        (t2.level_db, t2.pan, t2.mute, t2.invert),
        (MAX_MIX_DB, -1.0, true, true)
    );
    assert!(
        m.get(9).is_some(),
        "entries of tracks that no longer exist are kept"
    );

    // Markers: in session.json only, omitted without a snapshot.
    let mut sess = Session::new(show.clone(), None);
    sess.takes = vec![take(1, 0, 1000)];
    let id = sess.add_marker(1, 10, "Opener").unwrap();
    let v: Value = serde_json::from_str(&sess.to_json().unwrap()).unwrap();
    assert!(v["markers"][0].get("mix").is_none());
    assert!(sess.set_marker_mix(id, Some(MixSnapshot(vec![entry(2, -200.0, 0.333)]))));
    assert!(!sess.set_marker_mix(99, None));
    let v: Value = serde_json::from_str(&sess.to_json().unwrap()).unwrap();
    assert_eq!(
        v["markers"][0]["mix"],
        json!([{ "track_id": 2, "level_db": MIX_OFF_DB, "pan": 0.33 }])
    );
    assert_eq!(Session::from_json(&sess.to_json().unwrap()).unwrap(), sess);
}

fn take(id: u32, start: u64, len: u64) -> Take {
    Take {
        id,
        name: None,
        started_at: "2026-12-07T20:00:00Z".into(),
        start_sample: start,
        length_samples: len,
        folder: format!("Audio/T{id:03}"),
        spliced: id > 1,
        pre_roll_samples: 0,
        files: Vec::new(),
    }
}

#[test]
fn sections_inherit_the_mix_before_and_build_a_gain_schedule() {
    let mut show = ShowConfig::new("T", 3).unwrap();
    show.set_mix_level(&[1, 2, 3], -6.0).unwrap();
    let mut s = Session::new(show.clone(), None);
    s.takes = vec![take(1, 0, 1000), take(2, 1000, 1000)];
    let a = s.add_marker(1, 100, "A").unwrap();
    let b = s.add_marker(1, 500, "B").unwrap();
    let c = s.add_marker(2, 200, "C").unwrap(); // after the splice: 1200
    let snap_a = MixSnapshot(vec![entry(1, 0.0, -1.0)]);
    let snap_c = MixSnapshot(vec![entry(2, 3.0, 1.0)]);
    s.set_marker_mix(a, Some(snap_a.clone()));
    s.set_marker_mix(c, Some(snap_c.clone()));

    // Before the first: the base mix. B has none: it continues A's.
    assert_eq!(s.mix_in_effect(99), None);
    assert_eq!(s.mix_in_effect(100), Some(&snap_a));
    assert_eq!(s.mix_marker_at(700).unwrap().id, a);
    assert_eq!(s.section_at(700).unwrap().id, b);
    assert_eq!(s.mix_in_effect(1199), Some(&snap_a));
    assert_eq!(s.mix_in_effect(1200), Some(&snap_c));
    // A track a snapshot does not list uses its base mix.
    let t2 = show.track(2).unwrap();
    assert_eq!(snap_a.mix_for(t2).level_db, -6.0);

    // Sections at their timeline positions, across the splice; at one
    // position the higher ID wins.
    let d = s.add_marker(2, 200, "D").unwrap();
    let snap_d = MixSnapshot(vec![entry(3, -1.0, 0.0)]);
    s.set_marker_mix(d, Some(snap_d.clone()));
    let secs = s.mix_sections();
    assert_eq!(secs, vec![(100, &snap_a), (1200, &snap_d)]);
    assert_eq!(s.mix_in_effect(1200), Some(&snap_d));

    // The schedule: listening gains per section, the lane mute included.
    show.set_muted(1, true).unwrap();
    let g = GainSchedule::of_session(&s, &show);
    assert_eq!(g.base, listen_gains(&show));
    assert_eq!(g.base[0], (1, 0.0, 0.0), "muted lane");
    assert_eq!(g.sections.len(), 2);
    assert_eq!(g.sections[0].0, 100);
    assert_eq!(g.sections[0].1, listen_gains_in(&show, Some(&snap_a)));
    let (l, r) = TrackMix {
        level_db: -1.0,
        ..TrackMix::default()
    }
    .gains();
    assert_eq!(g.sections[1].1[2], (3, l, r));
}

#[test]
fn a_section_edit_starts_from_the_mix_in_effect() {
    let mut show = ShowConfig::new("T", 3).unwrap();
    show.set_pan(&[3], 0.5).unwrap();
    let inherited = MixSnapshot(vec![entry(1, -3.0, 0.0), entry(7, -9.0, 0.0)]);
    // A section without a snapshot copies the one in effect, filled in
    // with the base mix of every track, before the change.
    let full = inherited.filled(&show);
    assert_eq!(full.0.len(), 4);
    assert_eq!(full.get(3).unwrap().pan, 0.5);
    assert_eq!(full.get(7).unwrap().level_db, -9.0, "kept");
    let edited = full.edited(&show, &[1, 2], MixEdit::Move(-2.0));
    assert_eq!(edited.get(1).unwrap().level_db, -5.0);
    assert_eq!(edited.get(2).unwrap().level_db, -2.0);
    // An edit to a track a snapshot does not list starts from its base.
    let e = inherited.edited(&show, &[3, 99], MixEdit::Mute(true));
    assert_eq!(
        e.get(3).unwrap(),
        TrackMix {
            pan: 0.5,
            mute: true,
            ..TrackMix::default()
        }
    );
    assert_eq!(e.get(99), None, "unknown tracks are ignored");
    let mut m = TrackMix::default();
    MixEdit::Level(f64::NAN).apply(&mut m);
    MixEdit::Move(f64::INFINITY).apply(&mut m);
    MixEdit::Pan(2.0).apply(&mut m);
    MixEdit::Invert(true).apply(&mut m);
    assert_eq!(
        m,
        TrackMix {
            pan: 1.0,
            invert: true,
            ..TrackMix::default()
        }
    );
    // The base mix edit on the show, all or nothing.
    show.edit_mix(&[1, 2], MixEdit::Level(-4.0)).unwrap();
    assert!(show.edit_mix(&[1, 9], MixEdit::Level(0.0)).is_err());
    assert_eq!(show.track(1).unwrap().mix.level_db, -4.0);
    assert_eq!(MixSnapshot::of_show(&show).get(2).unwrap().level_db, -4.0);
}

/// What 0.5.0 reads from a marker and a song (no `deny_unknown_fields`):
/// a v0.6 session with section mixes loads there, `mix` ignored.
#[derive(serde::Deserialize)]
#[allow(dead_code)]
struct V05Marker {
    id: u32,
    take: u32,
    position_samples: u64,
    name: String,
    #[serde(default)]
    bpm: Option<f64>,
}

#[derive(serde::Deserialize)]
#[allow(dead_code)]
struct V05Song {
    id: u32,
    name: String,
}

#[derive(serde::Deserialize)]
struct V05Setlist {
    songs: Vec<V05Song>,
}

#[derive(serde::Deserialize)]
struct V05SessionShow {
    setlist: Option<V05Setlist>,
}

#[derive(serde::Deserialize)]
struct V05Session {
    version: u32,
    show: V05SessionShow,
    markers: Vec<V05Marker>,
}

#[test]
fn v06_sessions_with_section_mixes_load_in_v05() {
    let mut show = ShowConfig::new("T", 2).unwrap();
    show.section_mixes = true;
    let mut l = Setlist::default();
    l.add("Opener");
    l.songs[0].mix = Some(MixSnapshot(vec![entry(1, -6.0, 0.2)]));
    show.setlist = Some(l);
    let mut s = Session::new(show, None);
    s.takes = vec![take(1, 0, 1000)];
    let id = s.add_marker(1, 10, "Opener").unwrap();
    s.set_marker_mix(id, Some(MixSnapshot(vec![entry(2, 1.0, -0.5)])));
    let old: V05Session = serde_json::from_str(&s.to_json().unwrap()).unwrap();
    assert_eq!(old.version, 2, "still format version 2");
    assert_eq!(old.markers.len(), 1);
    assert_eq!(old.show.setlist.unwrap().songs.len(), 1);
}

#[test]
fn console_channel_round_trips_and_defaults_to_the_track_channel() {
    let mut show = ShowConfig::new("Wing", 4).unwrap();
    let ids: Vec<u32> = show.tracks().iter().map(|t| t.id).collect();
    show.set_console_route(ids[0], Some(ConsoleRoute::Channel(12)))
        .unwrap();
    show.set_console_route(ids[1], Some(ConsoleRoute::None))
        .unwrap();
    // A strip equal to the track's channel is the default.
    show.set_console_route(ids[2], Some(ConsoleRoute::Channel(3)))
        .unwrap();
    assert!(show
        .set_console_route(ids[3], Some(ConsoleRoute::Channel(0)))
        .is_err());
    let routes: Vec<Option<u32>> = show.tracks().iter().map(|t| t.console_channel()).collect();
    assert_eq!(routes, vec![Some(12), None, Some(3), Some(4)]);
    assert_eq!(show.tracks()[2].console, None);

    let out = show.to_json().unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["tracks"][0]["console_channel"], json!(12));
    assert_eq!(v["tracks"][1]["console_channel"], json!("none"));
    assert!(v["tracks"][2].get("console_channel").is_none(), "optional");
    assert_eq!(ShowConfig::from_json(&out).unwrap(), show);

    // Changing the channel moves a default route along, not a set one.
    show.set_channel(ids[2], 9).unwrap();
    show.set_channel(ids[0], 9).unwrap();
    assert_eq!(show.tracks()[2].console_channel(), Some(9));
    assert_eq!(show.tracks()[0].console_channel(), Some(12));

    // Hand-edited files: "None" in any case, 0 dropped, other text refused.
    let mut v: Value = serde_json::from_str(&out).unwrap();
    v["tracks"][1]["console_channel"] = json!("None");
    v["tracks"][2]["console_channel"] = json!(0);
    let back = ShowConfig::from_json(&v.to_string()).unwrap();
    assert_eq!(back.tracks()[1].console, Some(ConsoleRoute::None));
    assert_eq!(back.tracks()[2].console, None);
    v["tracks"][2]["console_channel"] = json!("strip 3");
    assert!(ShowConfig::from_json(&v.to_string()).is_err());
}
