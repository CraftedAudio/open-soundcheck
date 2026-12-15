// SPDX-License-Identifier: GPL-3.0-or-later

//! FR-45: each Preflight rule's passed, warning and failed cases.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::{Anchor, ClickSettings, ConsoleRoute, Setlist, TrackMode};

fn show(armed: &[u32]) -> ShowConfig {
    let mut s = ShowConfig::new("Test", 4).unwrap();
    s.rename_from_list("Kick\nSnare\nBass\nVox");
    for &id in armed {
        s.set_armed(id, true, None).unwrap();
    }
    s
}

fn device(rate: u32, host: &str) -> DeviceFacts {
    DeviceFacts {
        host: host.into(),
        name: "Interface".into(),
        sample_rate: rate,
        buffer_frames: Some(256),
        inputs: 32,
    }
}

#[test]
fn device_rate_host_and_missing() {
    let ok = check_device(Some(&device(48_000, "ASIO")), None, 48_000, true);
    assert_eq!(ok.status, CheckStatus::Passed, "{ok:?}");
    assert!(
        ok.reason.contains("buffer 256 frames (5.3 ms)"),
        "{}",
        ok.reason
    );

    let rate = check_device(Some(&device(44_100, "ASIO")), None, 48_000, true);
    assert_eq!(rate.status, CheckStatus::Failed);
    assert!(rate.reason.contains("44100 Hz"));

    let wasapi = check_device(Some(&device(48_000, "WASAPI")), None, 48_000, true);
    assert_eq!(wasapi.status, CheckStatus::Warning);
    // Not Windows: any host is fine.
    let core = check_device(Some(&device(48_000, "CoreAudio")), None, 48_000, false);
    assert_eq!(core.status, CheckStatus::Passed);

    let none = check_device(None, Some("busy"), 48_000, true);
    assert_eq!(none.status, CheckStatus::Failed);
    assert!(none.reason.contains("busy"));
}

#[test]
fn tracks_armed_unavailable_and_shared() {
    assert_eq!(check_tracks(&show(&[]), 32).status, CheckStatus::Failed);
    assert_eq!(check_tracks(&show(&[1, 2]), 32).status, CheckStatus::Passed);

    let mut s = show(&[1, 2, 3]);
    s.set_channel(3, 40).unwrap();
    let c = check_tracks(&s, 32);
    assert_eq!(c.status, CheckStatus::Failed);
    assert_eq!(
        c.details,
        ["Track 3 \"Bass\": channel 40 is above the device's 32 inputs"]
    );
    // A track that is not armed may be unavailable.
    s.set_armed(3, false, None).unwrap();
    assert_eq!(check_tracks(&s, 32).status, CheckStatus::Passed);

    let mut s = show(&[1, 2]);
    s.set_channel(2, 1).unwrap();
    let c = check_tracks(&s, 32);
    assert_eq!(c.status, CheckStatus::Warning);
    assert_eq!(
        c.details,
        ["Channel 1: Track 1 \"Kick\", Track 2 \"Snare\""]
    );

    // Play tracks are never armed and never counted.
    let mut s = show(&[1]);
    s.set_mode(4, TrackMode::Play).unwrap();
    s.set_channel(4, 99).unwrap();
    assert_eq!(check_tracks(&s, 32).status, CheckStatus::Passed);
}

#[test]
fn signal_silent_clipped_and_fine() {
    let s = show(&[1, 2, 3]);
    let fine = track_levels(&s, &[0.5, 0.1, 0.01]);
    assert_eq!(check_signal(&fine, 10).status, CheckStatus::Passed);

    // −60 dBFS is 0.001: just above is a signal, below is not.
    let levels = track_levels(&s, &[0.0011, 0.0009, 1.0]);
    assert!(!levels[0].no_signal());
    assert!(levels[1].no_signal());
    assert!(levels[2].clipped);
    let c = check_signal(&levels, 15);
    assert_eq!(c.status, CheckStatus::Warning);
    assert_eq!(c.reason, "1 track with no signal, 1 track clipped in 15 s.");
    assert_eq!(c.details.len(), 2);
    assert!(c.details[0].starts_with("Track 2 \"Snare\" (ch 2): no signal"));
    assert_eq!(
        c.details[1],
        "Track 3 \"Bass\" (ch 3): clipped, peak 0.0 dBFS"
    );

    // A track beyond the measured inputs was not heard, not silent.
    let mut s = show(&[1]);
    s.set_channel(1, 9).unwrap();
    let levels = track_levels(&s, &[0.5; 4]);
    assert_eq!(levels[0].peak_db, None);
    assert_eq!(check_signal(&levels, 10).status, CheckStatus::Warning);
}

#[test]
fn planned_length_from_setlist_or_three_hours() {
    let mut s = show(&[1]);
    assert_eq!(planned_show_s(&s), (3 * 3600, false));
    let mut list = Setlist::default();
    for t in [240, 300] {
        let id = list.add("Song");
        list.songs.iter_mut().find(|x| x.id == id).unwrap().target_s = Some(t);
    }
    list.add("No target");
    list.changeover_s = 30;
    s.setlist = Some(list);
    assert_eq!(planned_show_s(&s), (540 + 2 * 30, true));
}

#[test]
fn bytes_per_second_counts_armed_and_printed() {
    let mut s = show(&[1, 2]);
    assert_eq!(bytes_per_second(&s), 48_000.0 * 3.0 * 2.0);
    s.set_mode(4, TrackMode::Play).unwrap();
    s.set_print(4, true).unwrap();
    assert_eq!(bytes_per_second(&s), 48_000.0 * 3.0 * 3.0);
}

fn drive(free_s: f64, fs: &str, write: Option<f64>) -> DriveFacts {
    DriveFacts {
        role: DriveRole::Main,
        path: PathBuf::from("rec"),
        mount: Some(PathBuf::from("D:\\")),
        file_system: Some(fs.into()),
        network: false,
        free_bytes: Some((free_s * 1000.0) as u64),
        write_bytes_per_s: write,
        error: None,
    }
}

#[test]
fn drive_time_file_system_speed_and_place() {
    // 1000 bytes per second; planned 1 hour.
    let need = 1000.0;
    let check = |d: &DriveFacts, same: bool| check_drive(d, need, 3600, false, same);
    let ok = check(&drive(6000.0, "NTFS", Some(3000.0)), false);
    assert_eq!(ok.status, CheckStatus::Passed, "{ok:?}");

    let short = check(&drive(3000.0, "NTFS", None), false);
    assert_eq!(short.status, CheckStatus::Failed);
    assert!(
        short.reason.contains("less than a 1:00:00 show"),
        "{}",
        short.reason
    );
    let tight = check(&drive(5000.0, "NTFS", None), false);
    assert_eq!(tight.status, CheckStatus::Warning);

    let fat = check(&drive(9000.0, "FAT32", None), false);
    assert_eq!(fat.status, CheckStatus::Failed);
    assert!(fat.reason.contains("4 GB"));
    assert!(is_fat32("vfat") && is_fat32("msdos") && !is_fat32("exfat"));

    let slow = check(&drive(9000.0, "apfs", Some(2999.0)), false);
    assert_eq!(slow.status, CheckStatus::Failed);
    assert!(slow.reason.starts_with("Writes only"), "{}", slow.reason);

    let mut net = drive(9000.0, "smbfs", None);
    net.network = is_network_fs("smbfs");
    assert_eq!(check(&net, false).status, CheckStatus::Warning);

    let mut backup = drive(9000.0, "NTFS", None);
    backup.role = DriveRole::Backup;
    let same = check(&backup, true);
    assert_eq!(same.kind, CheckKind::BackupDrive);
    assert_eq!(same.status, CheckStatus::Warning);
    assert!(same.reason.contains("same drive"));

    // Worst first; the others follow in the details.
    let both = check(&drive(3000.0, "FAT32", None), false);
    assert_eq!(both.status, CheckStatus::Failed);
    assert!(both
        .details
        .iter()
        .any(|d| d.contains("4 GB") || d.contains("left")));

    let mut missing = drive(0.0, "NTFS", None);
    missing.error = Some("The backup drive is not there.".into());
    assert_eq!(check(&missing, false).status, CheckStatus::Failed);
}

#[test]
fn memory_power() {
    let gib = 1u64 << 30;
    assert_eq!(check_memory(None, Some(gib)).status, CheckStatus::Passed);
    assert_eq!(
        check_memory(Some(gib), Some(3 * gib)).status,
        CheckStatus::Passed
    );
    assert_eq!(
        check_memory(Some(gib), Some(gib + 5)).status,
        CheckStatus::Warning
    );
    assert_eq!(
        check_memory(Some(2 * gib), Some(gib)).status,
        CheckStatus::Failed
    );
    assert_eq!(check_memory(Some(gib), None).status, CheckStatus::Warning);

    assert_eq!(check_power(Ok(()), Some(false)).status, CheckStatus::Passed);
    assert_eq!(check_power(Ok(()), None).status, CheckStatus::Passed);
    assert_eq!(check_power(Ok(()), Some(true)).status, CheckStatus::Warning);
    let both = check_power(Err("no D-Bus".into()), Some(true));
    assert_eq!(both.status, CheckStatus::Warning);
    assert!(both.reason.contains("no D-Bus"));
    assert_eq!(both.details.len(), 1);
}

#[test]
fn console_names_by_console_channel() {
    let mut s = show(&[1]);
    // Bass takes its name from console channel 7.
    s.set_console_route(3, Some(ConsoleRoute::Channel(7)))
        .unwrap();
    s.set_console_route(4, Some(ConsoleRoute::None)).unwrap();
    let names = vec![
        (1, "Kick".to_owned()),
        (2, "Snare Top".to_owned()),
        (3, "Bass".to_owned()),
        (4, "Whatever".to_owned()),
        (7, "Bass DI".to_owned()),
    ];
    let c = check_console(&s, "Wing", Ok(&names));
    assert_eq!(c.status, CheckStatus::Warning);
    assert_eq!(
        c.details,
        [
            "Track 2 \"Snare\": the console's channel 2 is \"Snare Top\"",
            "Track 3 \"Bass\": the console's channel 7 is \"Bass DI\"",
        ]
    );
    let same = vec![
        (1, "Kick".to_owned()),
        (2, "Snare".to_owned()),
        (7, "Bass".into()),
    ];
    assert_eq!(
        check_console(&s, "Wing", Ok(&same)).status,
        CheckStatus::Passed
    );
    let none = check_console(&s, "Wing", Err("no answer from 10.0.0.4".into()));
    assert_eq!(none.status, CheckStatus::Warning);
}

#[test]
fn media_and_click() {
    let mut s = show(&[1]);
    let no = |_: &Path| false;
    let yes = |_: &Path| true;
    assert_eq!(check_media(&s, None, None, &no), None);

    s.set_mode(4, TrackMode::Play).unwrap();
    s.add_segment(4, "Show Media/Intro.wav", Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    let dir = Path::new("shows");
    assert_eq!(
        check_media(&s, Some(dir), Some(8), &yes).unwrap().status,
        CheckStatus::Passed
    );
    let missing = check_media(&s, Some(dir), Some(8), &no).unwrap();
    assert_eq!(missing.status, CheckStatus::Failed);
    assert_eq!(missing.reason, "Missing: Show Media/Intro.wav");
    assert_eq!(
        check_media(&s, None, Some(8), &yes).unwrap().status,
        CheckStatus::Failed
    );

    s.click = Some(ClickSettings::new(4));
    assert_eq!(
        check_media(&s, Some(dir), Some(8), &yes).unwrap().status,
        CheckStatus::Passed
    );
    s.set_channel(4, 12).unwrap();
    let out = check_media(&s, Some(dir), Some(8), &yes).unwrap();
    assert_eq!(out.status, CheckStatus::Failed);
    assert!(out.reason.contains("output 12"), "{}", out.reason);
    s.click = Some(ClickSettings::new(1));
    assert_eq!(
        check_media(&s, Some(dir), Some(16), &yes).unwrap().status,
        CheckStatus::Failed
    );
}

#[test]
fn summary_names_the_worst() {
    let mut r = PreflightResult {
        made_at: DateTime::parse_from_rfc3339("2026-12-12T19:30:00+01:00").unwrap(),
        show_name: "Test".into(),
        folder: PathBuf::from("rec"),
        listen_s: 10,
        checks: vec![Check::passed(CheckKind::Device, "ok")],
        levels: Vec::new(),
        device: None,
        drives: Vec::new(),
    };
    assert_eq!(r.summary(), "Passed");
    r.checks.push(Check::warning(CheckKind::Signal, "x"));
    r.checks.push(Check::warning(CheckKind::Console, "x"));
    assert_eq!(r.summary(), "2 warnings: Signal, Console");
    assert_eq!(r.status(), CheckStatus::Warning);
    r.checks.push(Check::failed(CheckKind::MainDrive, "x"));
    assert_eq!(r.summary(), "Failed: Main drive (and 2 warnings)");
    assert_eq!(r.status(), CheckStatus::Failed);
    assert_eq!(
        preflight_file_name(r.made_at.naive_local()),
        "Preflight 2026-12-12 19-30.html"
    );
}

#[test]
fn listen_time_is_a_show_setting() {
    let mut s = show(&[1]);
    assert_eq!(s.preflight_listen_s(), 10);
    let json = serde_json::to_string(&s).unwrap();
    assert!(
        !json.contains("preflight_listen_s"),
        "omitted at the default"
    );
    s.set_preflight_listen_s(90);
    assert_eq!(s.preflight_listen_s(), 60);
    s.set_preflight_listen_s(2);
    assert_eq!(s.preflight_listen_s(), 5);
    s.set_preflight_listen_s(30);
    let back = ShowConfig::from_json(&serde_json::to_string(&s).unwrap()).unwrap();
    assert_eq!(back.preflight_listen_s(), 30);
}

#[test]
fn strips_load_passed_warning_and_none() {
    use crate::{Strip, StripKind};
    let mut s = ShowConfig::new("Test", 64).unwrap();
    // No strip, or only strips that are off: no check.
    assert_eq!(check_strips(&s, 48_000, 2), None);
    let mut off = Strip::new(StripKind::SChannel);
    off.set_on(false);
    s.set_strip(&[1, 2], Some(off)).unwrap();
    assert_eq!(check_strips(&s, 48_000, 2), None);

    // At 48 kHz a Light strip is 0.0048 cores, an S-Channel 0.024:
    // 4 Light + 56 S-Channel = 1.3632 cores, 68 % of 2.
    let ids: Vec<u32> = s.tracks().iter().map(|t| t.id).collect();
    s.set_strip(&ids[..4], Some(Strip::new(StripKind::Light)))
        .unwrap();
    s.set_strip(&ids[4..60], Some(Strip::new(StripKind::SChannel)))
        .unwrap();
    let c = check_strips(&s, 48_000, 2).unwrap();
    assert_eq!(c.kind, CheckKind::Strips);
    assert_eq!(c.status, CheckStatus::Passed, "{}", c.reason);
    assert!(
        c.reason
            .contains("60 strips (4 Light, 56 S-Channel) need about 1.36 of the 2 cores"),
        "{}",
        c.reason
    );
    assert!(c.reason.contains("(68 %)"), "{}", c.reason);
    assert_eq!(c.details.len(), 60);
    assert!(c.details[0].contains("Light"), "{:?}", c.details);
    assert!(c.details[4].contains("S-Channel"), "{:?}", c.details);

    // Above 70 % warns: 4 more S-Channel strips make 1.4592 cores, 73 %.
    s.set_strip(&ids[60..], Some(Strip::new(StripKind::SChannel)))
        .unwrap();
    let c = check_strips(&s, 48_000, 2).unwrap();
    assert_eq!(c.status, CheckStatus::Warning, "{}", c.reason);
    assert!(c.reason.contains("(73 %)"), "{}", c.reason);
    // The same strips on more cores, or at a lower rate (67 %), pass.
    let passes = |rate, threads| check_strips(&s, rate, threads).unwrap().status;
    assert_eq!(passes(48_000, 3), CheckStatus::Passed);
    assert_eq!(passes(44_100, 2), CheckStatus::Passed);
    assert_eq!(passes(96_000, 2), CheckStatus::Warning);
    // 0 threads counts as 1.
    assert_eq!(passes(48_000, 0), CheckStatus::Warning);
}
