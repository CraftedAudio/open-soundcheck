// SPDX-License-Identifier: GPL-3.0-or-later

//! Import preview and apply (FR-28) under the track rules (FR-18, FR-19,
//! FR-22, FR-26).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use osmt_console::{parse_channel_list, ConsoleChannel, ImportOptions, ImportPlan, Mapping};
use osmt_core::{preset_color, ShowConfig};

fn ch(channel: u32, name: &str, color: Option<&str>) -> ConsoleChannel {
    ConsoleChannel {
        channel,
        name: name.into(),
        color: color.and_then(preset_color).map(str::to_owned),
    }
}

fn names(s: &ShowConfig) -> Vec<&str> {
    s.tracks().iter().map(|t| t.name.as_str()).collect()
}

fn ids(s: &ShowConfig) -> Vec<u32> {
    s.tracks().iter().map(|t| t.id).collect()
}

fn channels(s: &ShowConfig) -> Vec<u32> {
    s.tracks().iter().map(|t| t.channel).collect()
}

#[test]
fn by_channel_number_names_and_colors() {
    let mut show = ShowConfig::new("x", 4).unwrap();
    show.set_channel(3, 17).unwrap(); // Track 3 moved to channel 17
    show.set_color(&[2], Some("#123456")).unwrap();
    show.move_lanes(&[4], Some(1)).unwrap(); // lane order 4,1,2,3
    let lanes_before = show.lane_ids();
    let ids_before = ids(&show);
    let console = vec![
        ch(1, "Kick", Some("red")),
        ch(2, "Snare", None),
        ch(3, "Hat", Some("green")),
        ch(4, "Tom", Some("blue")),
        ch(17, "Vox", None),
    ];

    let before = show.clone();
    let plan = ImportPlan::new(&show, &console, ImportOptions::default());
    assert_eq!(show, before, "planning changes nothing");
    let unmatched: Vec<u32> = plan.unmatched().map(|r| r.console.channel).collect();
    assert_eq!(unmatched, [3], "no track on channel 3");
    assert_eq!(plan.change_count(), 4);
    assert_eq!(plan.rows[4].track_number, Some(3));

    assert_eq!(plan.apply(&mut show).unwrap(), 4);
    assert_eq!(names(&show), ["Kick", "Snare", "Vox", "Tom"]);
    assert_eq!(channels(&show), [1, 2, 17, 4], "channels unchanged");
    assert_eq!(ids(&show), ids_before);
    assert_eq!(show.lane_ids(), lanes_before);
    let colors: Vec<Option<&str>> = show.tracks().iter().map(|t| t.color.as_deref()).collect();
    assert_eq!(
        colors,
        [
            preset_color("red"),
            Some("#123456"), // console has no color: kept
            None,
            preset_color("blue")
        ]
    );
}

#[test]
fn raising_the_track_count_adds_only_missing_tracks() {
    let mut show = ShowConfig::new("x", 2).unwrap();
    show.rename(1, "Kick").unwrap();
    let console = parse_channel_list("1,Kick In\n2,\n3,Hat\n6,Vox\n").channels;
    let opts = ImportOptions {
        raise_track_count: true,
        ..Default::default()
    };
    let plan = ImportPlan::new(&show, &console, opts);
    assert_eq!((plan.old_track_count, plan.new_track_count), (2, 4));
    assert!(plan.rows[2].new_track);
    assert_eq!(plan.rows[3].new_channel, Some(6));
    plan.apply(&mut show).unwrap();
    assert_eq!(names(&show), ["Kick In", "Track-02", "Hat", "Vox"]);
    assert_eq!(ids(&show), [1, 2, 3, 4]);
    assert_eq!(
        channels(&show),
        [1, 2, 3, 6],
        "new tracks on the console's channels"
    );

    // Never lowers the count.
    let plan = ImportPlan::new(&show, &console[..1], opts);
    assert_eq!(plan.new_track_count, 4);
}

#[test]
fn empty_names_skipped_or_reset() {
    let mut show = ShowConfig::new("x", 2).unwrap();
    show.rename(1, "Kick").unwrap();
    show.rename(2, "Snare").unwrap();
    let console = vec![ch(1, "", None), ch(2, "  ", None)];
    let plan = ImportPlan::new(&show, &console, ImportOptions::default());
    assert_eq!(plan.change_count(), 0);
    let opts = ImportOptions {
        skip_empty_names: false,
        ..Default::default()
    };
    ImportPlan::new(&show, &console, opts)
        .apply(&mut show)
        .unwrap();
    assert_eq!(names(&show), ["Track-01", "Track-02"], "FR-18 defaults");
}

#[test]
fn names_or_colors_only() {
    let mut show = ShowConfig::new("x", 1).unwrap();
    let console = vec![ch(1, "Kick", Some("red"))];
    let opts = ImportOptions {
        names: false,
        ..Default::default()
    };
    ImportPlan::new(&show, &console, opts)
        .apply(&mut show)
        .unwrap();
    assert_eq!(names(&show), ["Track-01"]);
    assert_eq!(show.tracks()[0].color.as_deref(), preset_color("red"));
}

#[test]
fn track_order_sets_channel_numbers() {
    let mut show = ShowConfig::new("x", 3).unwrap();
    let console = parse_channel_list("Ch,Name\n17,Kick\n18,Snare\n33,Vox\n40,Extra\n").channels;
    let opts = ImportOptions {
        mapping: Mapping::TrackOrder,
        ..Default::default()
    };
    let plan = ImportPlan::new(&show, &console, opts);
    assert_eq!(plan.unmatched().count(), 1, "4 rows, 3 tracks");
    plan.apply(&mut show).unwrap();
    assert_eq!(names(&show), ["Kick", "Snare", "Vox"]);
    assert_eq!(channels(&show), [17, 18, 33]);

    let opts = ImportOptions {
        raise_track_count: true,
        ..opts
    };
    ImportPlan::new(&show, &console, opts)
        .apply(&mut show)
        .unwrap();
    assert_eq!(channels(&show), [17, 18, 33, 40]);
}

#[test]
fn fr22_tracks_above_the_console_keep_their_channel() {
    // A 40-track show reading a 32-channel console: tracks on 33–40 are
    // left alone, and their channel survives save and load.
    let mut show = ShowConfig::new("x", 40).unwrap();
    let console: Vec<ConsoleChannel> = (1..=32).map(|n| ch(n, &format!("In {n}"), None)).collect();
    ImportPlan::new(&show, &console, ImportOptions::default())
        .apply(&mut show)
        .unwrap();
    let t = &show.tracks()[35];
    assert_eq!((t.name.as_str(), t.channel), ("Track-36", 36));
    let back = ShowConfig::from_json(&show.to_json().unwrap()).unwrap();
    assert_eq!(back, show);
}

#[test]
fn duplicate_channels_go_to_the_first_track() {
    let mut show = ShowConfig::new("x", 3).unwrap();
    show.set_channel(3, 1).unwrap();
    ImportPlan::new(&show, &[ch(1, "Kick", None)], ImportOptions::default())
        .apply(&mut show)
        .unwrap();
    assert_eq!(names(&show), ["Kick", "Track-02", "Track-03"]);
}
