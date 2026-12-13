// SPDX-License-Identifier: GPL-3.0-or-later

//! FR-45: the preflight report as a golden file (a failed drive, warnings
//! for signal, console and power, a passed device, the levels heard). Set
//! `OSMT_BLESS=1` to rewrite the golden file after a deliberate change
//! (then check it by hand in a browser and its print preview).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use chrono::DateTime;
use osmt_core::preflight::{
    check_console, check_device, check_drive, check_memory, check_power, check_signal,
    check_tracks, planned_show_s, track_levels,
};
use osmt_core::{
    preflight_html, CheckStatus, DeviceFacts, DriveFacts, DriveRole, PreflightResult, ShowConfig,
};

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

#[test]
fn preflight_report_golden() {
    let mut show = ShowConfig::new("Club <Night> & Co", 5).unwrap();
    show.rename_from_list("Kick\nSnare\nBass\nVox\nSpare");
    for id in 1..=4 {
        show.set_armed(id, true, None).unwrap();
    }
    show.set_preflight_listen_s(15);
    let device = DeviceFacts {
        host: "ASIO".into(),
        name: "Yamaha Steinberg USB ASIO".into(),
        sample_rate: 48_000,
        buffer_frames: Some(256),
        inputs: 34,
    };
    // Kick clips, Vox is silent.
    let levels = track_levels(&show, &[1.0, 0.25, 0.05, 0.0]);
    let (planned, from_setlist) = planned_show_s(&show);
    let need = osmt_core::preflight::bytes_per_second(&show);
    let main = DriveFacts {
        role: DriveRole::Main,
        path: PathBuf::from("D:/Shows/Club Night"),
        mount: Some(PathBuf::from("D:\\")),
        file_system: Some("FAT32".into()),
        network: false,
        free_bytes: Some(400_000_000_000),
        write_bytes_per_s: Some(80_000_000.0),
        error: None,
    };
    let backup = DriveFacts {
        role: DriveRole::Backup,
        path: PathBuf::from("E:/Backup/Club Night"),
        mount: Some(PathBuf::from("E:\\")),
        file_system: Some("exFAT".into()),
        network: false,
        free_bytes: Some(2_000_000_000),
        write_bytes_per_s: Some(1_000_000.0),
        error: None,
    };
    let names = vec![
        (1, "Kick".to_owned()),
        (2, "Snare Top".to_owned()),
        (3, "Bass".to_owned()),
        (4, "Vox".to_owned()),
    ];
    let checks = vec![
        check_device(Some(&device), None, 48_000, true),
        check_tracks(&show, device.inputs),
        check_signal(&levels, show.preflight_listen_s()),
        check_drive(&main, need, planned, from_setlist, false),
        check_drive(&backup, need, planned, from_setlist, false),
        check_memory(Some(115_200_000), Some(12_000_000_000)),
        check_power(Ok(()), Some(true)),
        check_console(&show, "Wing", Ok(&names)),
    ];
    let r = PreflightResult {
        made_at: DateTime::parse_from_rfc3339("2026-12-12T19:30:05+01:00").unwrap(),
        show_name: show.name.clone(),
        folder: PathBuf::from("D:/Shows/Club Night"),
        listen_s: show.preflight_listen_s(),
        checks,
        levels,
        device: Some(device),
        drives: vec![main, backup],
    };
    assert_eq!(r.status(), CheckStatus::Failed);
    assert_eq!(
        r.summary(),
        "Failed: Main drive, Backup drive (and 3 warnings)"
    );
    golden("preflight-report.html", &preflight_html(&r));
}
