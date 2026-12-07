// SPDX-License-Identifier: GPL-3.0-or-later

//! FR-36 with a simulated MIDI source: the listener reports program changes
//! on the chosen channel only, skips everything else, reports a missing or
//! removed port and reopens it when it comes back. The source has no way to
//! send, so nothing is ever sent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver};
use osmt_remote::*;

const WAIT: Duration = Duration::from_secs(5);

fn config(port: &str, channel: Option<u8>) -> MidiConfig {
    MidiConfig {
        poll: Duration::from_millis(20),
        ..MidiConfig::new(port, channel)
    }
}

fn listen(sim: &SimMidi, cfg: MidiConfig) -> (MidiListener, Receiver<MidiEvent>) {
    let (tx, rx) = unbounded();
    let wake: WakeFn = Arc::new(|| {});
    let l = MidiListener::start(Arc::new(sim.clone()), cfg, tx, wake).unwrap();
    (l, rx)
}

fn next(rx: &Receiver<MidiEvent>) -> MidiEvent {
    rx.recv_timeout(WAIT).expect("an event")
}

fn program(e: MidiEvent) -> (u8, u8) {
    match e {
        MidiEvent::Program { change, .. } => (change.channel, change.program),
        other => panic!("expected a program change, got {other:?}"),
    }
}

#[test]
fn only_program_changes_on_the_chosen_channel_arrive() {
    let sim = SimMidi::with_ports(&["Console MIDI"]);
    let (_l, rx) = listen(&sim, config("Console MIDI", Some(3)));
    assert_eq!(next(&rx), MidiEvent::Connected("Console MIDI".into()));
    assert_eq!(sim.open_count("Console MIDI"), 1);
    // Bank select + PC on channel 3; a PC on channel 4; notes on 3.
    sim.receive(
        "Console MIDI",
        &[0xB2, 0x00, 0x00, 0xB2, 0x20, 0x01, 0xC2, 0x04],
    );
    sim.receive("Console MIDI", &[0xC3, 0x09]);
    sim.receive("Console MIDI", &[0x92, 60, 100, 0xF8]);
    // Running status: two more on channel 3.
    sim.receive("Console MIDI", &[0xC2, 0x05, 0x06]);
    assert_eq!(program(next(&rx)), (3, 4));
    assert_eq!(program(next(&rx)), (3, 5));
    assert_eq!(program(next(&rx)), (3, 6));
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn all_channels_when_none_is_chosen() {
    let sim = SimMidi::with_ports(&["A", "B"]);
    let (_l, rx) = listen(&sim, config("B", None));
    assert_eq!(next(&rx), MidiEvent::Connected("B".into()));
    sim.receive("A", &[0xC0, 1]); // another port: not listened to
    sim.receive("B", &[0xC0, 2, 0xCF, 3]);
    assert_eq!(program(next(&rx)), (1, 2));
    assert_eq!(program(next(&rx)), (16, 3));
    assert_eq!(sim.open_count("A"), 0);
}

#[test]
fn a_removed_port_is_reported_and_reopened_when_it_returns() {
    let sim = SimMidi::with_ports(&[]);
    let (l, rx) = listen(&sim, config("USB MIDI", None));
    // Missing at start: reported once.
    assert!(matches!(next(&rx), MidiEvent::Lost(p, _) if p == "USB MIDI"));
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    sim.plug("USB MIDI");
    assert_eq!(next(&rx), MidiEvent::Connected("USB MIDI".into()));
    sim.receive("USB MIDI", &[0xC0, 7]);
    assert_eq!(program(next(&rx)), (1, 7));
    // Unplugged: lost; nothing arrives; plugged back: open again.
    sim.unplug("USB MIDI");
    assert!(matches!(next(&rx), MidiEvent::Lost(p, _) if p == "USB MIDI"));
    assert_eq!(sim.receive("USB MIDI", &[0xC0, 8]), 0);
    sim.plug("USB MIDI");
    assert_eq!(next(&rx), MidiEvent::Connected("USB MIDI".into()));
    sim.receive("USB MIDI", &[0xC0, 9]);
    assert_eq!(program(next(&rx)), (1, 9));
    // Dropping the listener closes the port.
    drop(l);
    assert_eq!(sim.open_count("USB MIDI"), 0);
}
