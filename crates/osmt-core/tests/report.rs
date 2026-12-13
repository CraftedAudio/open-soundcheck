// SPDX-License-Identifier: GPL-3.0-or-later

//! FR-44: the show report as a golden file (a recording with pre-roll, a
//! splice, a printed click, a setlist with a song not played, markers, a
//! clipped and a silent track, dropouts, a backup and a file that could
//! not be read), and v0.7 sessions with `stats` loading in 0.6.0. Set
//! `OSMT_BLESS=1` to rewrite the golden file after a deliberate change
//! (then check it by hand in a browser and its print preview).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use chrono::DateTime;
use osmt_core::{
    report_html, BackupLink, DeviceInfo, FileStats, MarkerKind, MarkerSource, MarkerVia, NewMarker,
    ReportInput, ReportRun, Session, Setlist, ShowConfig, Take, TakeFile, TrackMode,
};

const RATE: u64 = 48_000;

fn golden(name: &str, got: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(name);
    if std::env::var_os("OSMT_BLESS").is_some() {
        std::fs::write(&path, got).unwrap();
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (run with OSMT_BLESS=1)", path.display()))
        .replace("\r\n", "\n");
    assert_eq!(got, want, "{name} differs from the golden file");
}

fn stats(peak_db: f64, rms_db: f64, clips: u64, signal: bool) -> Option<FileStats> {
    Some(FileStats {
        peak_db,
        rms_db,
        clips,
        signal,
    })
}

fn file(track_id: u32, name: &str, take: u32, stats: Option<FileStats>) -> TakeFile {
    TakeFile {
        track_id,
        file: format!("{name}_{take:03}.wav"),
        stats,
    }
}

fn session() -> Session {
    let mut show = ShowConfig::new("Club <Night> & Co", 6).unwrap();
    show.rename_from_list("Kick\nSnare\nBass\nVox\nClick\nSpare");
    show.set_mode(5, TrackMode::Play).unwrap();
    show.set_print(5, true).unwrap();
    show.set_channel(5, 33).unwrap();
    let mut list = Setlist::default();
    for (name, target) in [("Opener", 240), ("Ballad", 300), ("Encore", 200)] {
        let id = list.add(name);
        list.songs.iter_mut().find(|s| s.id == id).unwrap().target_s = Some(target);
    }
    list.changeover_s = 60;
    show.setlist = Some(list);
    let mut s = Session::new(
        show,
        Some(DeviceInfo {
            host: "ASIO".into(),
            name: "Yamaha Steinberg USB ASIO".into(),
            channels: 34,
        }),
    );
    s.backup = Some(BackupLink {
        path: Some(PathBuf::from("E:/Backup/Club Night")),
        of: None,
    });
    // Take 1: 30 s pre-roll, then 10 minutes; take 2: a 9-minute splice.
    let t1 = 630 * RATE;
    s.takes = vec![
        Take {
            id: 1,
            name: Some("Set 1".into()),
            started_at: "2026-12-05T20:01:13Z".into(),
            start_sample: 0,
            length_samples: t1,
            folder: "Audio/T001".into(),
            spliced: false,
            pre_roll_samples: 30 * RATE,
            files: vec![
                file(1, "Kick", 1, stats(-0.0, -18.31, 3, true)),
                file(2, "Snare", 1, stats(-4.2, -22.5, 0, true)),
                file(3, "Bass", 1, stats(-9.87, -24.04, 0, true)),
                file(4, "Vox", 1, stats(-144.0, -144.0, 0, false)),
                file(5, "Click", 1, stats(-144.0, -144.0, 0, false)),
            ],
        },
        Take {
            id: 2,
            name: None,
            started_at: "2026-12-05T20:11:43Z".into(),
            start_sample: t1,
            length_samples: 540 * RATE,
            folder: "Audio/T002".into(),
            spliced: true,
            pre_roll_samples: 0,
            files: vec![
                file(1, "Kick", 2, stats(-1.5, -18.31, 0, true)),
                file(2, "Snare", 2, stats(-3.9, -21.0, 0, true)),
                file(3, "Bass", 2, None),
                file(4, "Vox", 2, stats(-144.0, -144.0, 0, false)),
                file(5, "Click", 2, stats(-144.0, -144.0, 0, false)),
            ],
        },
    ];
    let marker = |take, at_s: u64, name: &str, source, kind, song, via| NewMarker {
        take,
        position_samples: at_s * RATE,
        name: name.into(),
        source,
        kind,
        song,
        tempo: None,
        via,
        mix: None,
    };
    for m in [
        marker(
            1,
            60,
            "Opener",
            MarkerSource::Go,
            Some(MarkerKind::SongStart),
            Some(1),
            None,
        ),
        marker(1, 180, "Bridge", MarkerSource::Manual, None, None, None),
        marker(
            1,
            305,
            "Opener end",
            MarkerSource::Auto,
            Some(MarkerKind::SongEnd),
            Some(1),
            None,
        ),
        marker(
            1,
            400,
            "Ballad",
            MarkerSource::Remote,
            Some(MarkerKind::SongStart),
            Some(2),
            Some(MarkerVia::Midi),
        ),
        marker(2, 120, "Scene 12", MarkerSource::Console, None, None, None),
    ] {
        s.add_marker_with(m).unwrap();
    }
    s
}

#[test]
fn show_report_golden() {
    let s = session();
    let html = report_html(&ReportInput {
        session: &s,
        folder: Path::new("D:/Shows/Club Night 2026-12-05"),
        made_at: DateTime::parse_from_rfc3339("2026-12-05T22:12:40+01:00").unwrap(),
        run: Some(ReportRun {
            dropout_frames: 128,
            backup_stopped: Some(false),
            print_silence_frames: 0,
            schedule: Vec::new(),
        }),
        unreadable: vec!["Audio/T002/Bass_002.wav: file not found".into()],
        preflight: None,
    });
    // Self-contained: no script, no external resource.
    for bad in ["<script", "src=", "href=", "http", "@import", "url("] {
        assert!(!html.contains(bad), "report contains {bad}");
    }
    golden("show-report.html", &html);
}

#[test]
fn a_scheduled_run_lists_what_the_schedule_did() {
    let s = session();
    let html = report_html(&ReportInput {
        session: &s,
        folder: Path::new("D:/Shows/2026-12-05 Club Night"),
        made_at: DateTime::parse_from_rfc3339("2026-12-05T23:12:40+01:00").unwrap(),
        run: Some(ReportRun {
            schedule: vec![
                "19:30:00 Armed".into(),
                "20:04:12 Started on signal: Kick & Snare".into(),
                "22:55:31 Stopped after 10 min of silence".into(),
            ],
            ..ReportRun::default()
        }),
        unreadable: Vec::new(),
        preflight: None,
    });
    assert!(html.contains(
        "<tr><th>Schedule</th><td>19:30:00 Armed<br>20:04:12 Started on signal: Kick &amp; Snare<br>22:55:31 Stopped after 10 min of silence</td></tr>"
    ));
}

#[test]
fn a_later_report_says_the_run_is_unknown_and_spare_tracks_are_left_out() {
    let s = session();
    let html = report_html(&ReportInput {
        session: &s,
        folder: Path::new("x"),
        made_at: DateTime::parse_from_rfc3339("2026-12-06T10:00:00Z").unwrap(),
        run: None,
        unreadable: Vec::new(),
        preflight: Some("Preflight 2026-12-06 09-30.html".into()),
    });
    assert!(html.contains("not known: this report was made after the recording"));
    assert!(!html.contains("Dropouts:"));
    // Track 6 has no files: not listed.
    assert!(!html.contains("Spare"));
    // Warnings list the clipped and the silent track, not the printed click.
    assert!(html.contains("<li>Kick (ch 1) clipped: 3 clipped runs, peak 0.0 dBFS</li>"));
    assert!(html.contains("<li>Vox (ch 4): no signal</li>"));
    assert!(!html.contains("Click (printed) (ch 33): no signal"));
    // FR-45: the folder's latest preflight report is linked.
    assert!(html.contains(
        "<tr><th>Preflight</th><td><a href=\"Preflight%202026-12-06%2009-30.html\">Preflight 2026-12-06 09-30.html</a></td></tr>"
    ));
}

/// What 0.6.0 reads from a session's takes (no `deny_unknown_fields`).
#[derive(serde::Deserialize)]
struct V06TakeFile {
    track_id: u32,
    file: String,
}

#[derive(serde::Deserialize)]
struct V06Take {
    id: u32,
    length_samples: u64,
    files: Vec<V06TakeFile>,
}

#[derive(serde::Deserialize)]
struct V06Session {
    version: u32,
    takes: Vec<V06Take>,
}

#[test]
fn v07_sessions_with_stats_load_in_v06_and_round_trip() {
    let s = session();
    let json = s.to_json().unwrap();
    assert!(json.contains("\"stats\""));
    let old: V06Session = serde_json::from_str(&json).unwrap();
    assert_eq!(old.version, 2);
    assert_eq!(old.takes.len(), 2);
    assert_eq!(old.takes[0].id, 1);
    assert_eq!(old.takes[1].length_samples, 540 * RATE);
    assert_eq!(old.takes[0].files[0].track_id, 1);
    assert_eq!(old.takes[0].files[0].file, "Kick_001.wav");
    // Round trip; a file without stats has no `stats` key.
    let back = Session::from_json(&json).unwrap();
    assert_eq!(back.takes, s.takes);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(v["takes"][1]["files"][2].get("stats").is_none());
    assert_eq!(v["takes"][0]["files"][1]["stats"]["rms_db"], -22.5);
}
