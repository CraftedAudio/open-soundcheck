// SPDX-License-Identifier: GPL-3.0-or-later

//! FR-46: the show's `schedule` in JSON (SPEC's example, the optional start
//! level, repair of a hand-edited file) and its round trip.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use osmt_core::{Schedule, ShowConfig, StartMode};
use serde_json::Value;

#[test]
fn a_show_with_a_schedule_round_trips() {
    let mut show = ShowConfig::new("Club Night", 4).unwrap();
    let plain = show.to_json().unwrap();
    assert!(!plain.contains("schedule"), "omitted when there is none");
    show.schedule = Some(Schedule {
        stop_after_silence_min: Some(10),
        stop_not_before: Some(chrono::NaiveTime::from_hms_opt(22, 30, 0).unwrap()),
        ..Schedule::default()
    });
    let json = show.to_json().unwrap();
    let v: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        v["schedule"],
        serde_json::json!({ "enabled": true, "date": null, "arm_at": "18:00", "start": "signal",
            "start_at": "20:00", "stop_after_silence_min": 10, "stop_not_before": "22:30" })
    );
    let back = ShowConfig::from_json(&json).unwrap();
    assert_eq!(back, show);
}

#[test]
fn the_spec_example_loads_and_a_hand_edit_is_repaired() {
    let show = ShowConfig::new("Club Night", 2).unwrap();
    let mut v: Value = serde_json::from_str(&show.to_json().unwrap()).unwrap();
    v["schedule"] = serde_json::json!({ "enabled": true, "date": "2026-12-31", "arm_at": "19:30",
        "start": "time", "start_at": "20:00", "stop_after_silence_min": 900,
        "stop_not_before": null, "start_level_db": -5.0 });
    let show = ShowConfig::from_json(&v.to_string()).unwrap();
    let s = show.schedule.unwrap();
    assert_eq!(s.start, StartMode::Time);
    assert_eq!(s.stop_after_silence_min, Some(60));
    assert_eq!(s.start_level_db(), -10.0);
    assert_eq!(s.date.unwrap().to_string(), "2026-12-31");
    // A time that is not HH:MM refuses the file, as any invalid field does.
    v["schedule"]["arm_at"] = "half past seven".into();
    assert!(ShowConfig::from_json(&v.to_string()).is_err());
}
