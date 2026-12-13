// SPDX-License-Identifier: GPL-3.0-or-later

//! OSC remote over real UDP on the loopback interface (Milestone 10, FR-17).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver};
use osmt_remote::osc::STOP_NEEDS_CONFIRM;
use osmt_remote::{
    BackupStatus, MarkerStatus, OscConfig, OscServer, RemoteCommand, RemoteMessage, RemoteRequest,
    RemoteSource, RemoteStatus, SetlistStatus, StatusBoard, TransportMode,
};
use rosc::{OscBundle, OscMessage, OscPacket, OscTime, OscType};

const WAIT: Duration = Duration::from_secs(5);

struct Rig {
    server: OscServer,
    rx: Receiver<RemoteRequest>,
    board: StatusBoard,
    wakes: Arc<AtomicUsize>,
    client: UdpSocket,
}

fn rig_with(config: OscConfig) -> Rig {
    let (tx, rx) = unbounded();
    let board = StatusBoard::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let server = OscServer::start(
        &config,
        tx,
        board.clone(),
        Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .unwrap();
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    Rig {
        server,
        rx,
        board,
        wakes,
        client,
    }
}

fn local() -> OscConfig {
    OscConfig {
        bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0, // a free port, so tests can run in parallel
        ..OscConfig::default()
    }
}

fn rig() -> Rig {
    rig_with(local())
}

fn msg(addr: &str, args: Vec<OscType>) -> OscPacket {
    OscPacket::Message(OscMessage {
        addr: addr.into(),
        args,
    })
}

impl Rig {
    fn send(&self, packet: &OscPacket) {
        self.send_raw(&rosc::encoder::encode(packet).unwrap());
    }

    fn send_raw(&self, bytes: &[u8]) {
        self.client
            .send_to(bytes, self.server.local_addr())
            .unwrap();
    }

    fn next(&self) -> RemoteRequest {
        self.rx.recv_timeout(WAIT).expect("no command arrived")
    }

    /// Sends `/osmt/play` as a marker and checks that it is the next command,
    /// so anything sent before it was ignored (UDP on loopback keeps order).
    fn assert_nothing_before_sentinel(&self) {
        self.send(&msg("/osmt/play", vec![]));
        assert_eq!(self.next().command, RemoteCommand::Play);
    }

    /// Next packet from the server, as its messages.
    fn reply(&self) -> Option<Vec<OscMessage>> {
        let t0 = Instant::now();
        let mut buf = [0u8; 65_536];
        while t0.elapsed() < WAIT {
            if let Ok((n, _)) = self.client.recv_from(&mut buf) {
                let (_, p) = rosc::decoder::decode_udp(&buf[..n]).unwrap();
                let mut v = Vec::new();
                osmt_remote::osc::flatten(p, &mut v);
                return Some(v);
            }
        }
        None
    }
}

fn arg<'a>(msgs: &'a [OscMessage], addr: &str) -> &'a [OscType] {
    &msgs
        .iter()
        .find(|m| m.addr == addr)
        .unwrap_or_else(|| panic!("no {addr} in {msgs:?}"))
        .args
}

#[test]
fn every_address_gives_its_command_from_the_sender() {
    let r = rig();
    let me = r.client.local_addr().unwrap();
    let cases = [
        ("/osmt/play", RemoteCommand::Play),
        ("/osmt/pause", RemoteCommand::Pause),
        ("/osmt/toggle", RemoteCommand::TogglePlay),
        ("/osmt/start", RemoteCommand::GoToStart),
        ("/osmt/marker/prev", RemoteCommand::PrevMarker),
        ("/osmt/marker/next", RemoteCommand::NextMarker),
        ("/osmt/loop", RemoteCommand::ToggleLoop),
        ("/osmt/marker", RemoteCommand::AddMarker(None)),
        ("/osmt/record", RemoteCommand::Record),
        ("/osmt/splice", RemoteCommand::Splice),
        ("/osmt/automark/on", RemoteCommand::AutoMarkers(true)),
        ("/osmt/automark/off", RemoteCommand::AutoMarkers(false)),
        ("/osmt/go", RemoteCommand::Go),
        ("/osmt/tap", RemoteCommand::Tap),
        ("/osmt/click/on", RemoteCommand::Click(true)),
        ("/osmt/click/off", RemoteCommand::Click(false)),
    ];
    let n = cases.len();
    for (addr, want) in cases {
        // Both styles: no argument, and a button press (1.0).
        r.send(&msg(addr, vec![]));
        r.send(&msg(addr, vec![OscType::Float(1.0)]));
        for _ in 0..2 {
            let got = r.next();
            assert_eq!(got.command, want, "{addr}");
            assert_eq!(got.from, RemoteSource::Osc(me));
        }
    }
    assert_eq!(r.wakes.load(Ordering::SeqCst), n * 2);
}

#[test]
fn next_song_takes_a_setlist_number() {
    let r = rig();
    use OscType::*;
    r.send(&msg("/osmt/song/next", vec![Int(3)]));
    assert_eq!(r.next().command, RemoteCommand::NextSong(Some(3)));
    r.send(&msg("/osmt/song/next", vec![Float(2.0)]));
    assert_eq!(r.next().command, RemoteCommand::NextSong(Some(2)));
    // No number, a release (0), a fraction or a negative: nothing.
    for args in [
        vec![],
        vec![Int(0)],
        vec![Float(2.5)],
        vec![Int(-1)],
        vec![String("x".into())],
    ] {
        r.send(&msg("/osmt/song/next", args));
    }
    r.assert_nothing_before_sentinel();
}

#[test]
fn tempo_takes_a_bpm() {
    let r = rig();
    use OscType::*;
    r.send(&msg("/osmt/tempo", vec![Float(126.5)]));
    assert_eq!(r.next().command, RemoteCommand::ClickTempo(126.5));
    r.send(&msg("/osmt/tempo", vec![Int(90)]));
    assert_eq!(r.next().command, RemoteCommand::ClickTempo(90.0));
    // No number, a release (0), a negative or text: nothing.
    for args in [
        vec![],
        vec![Float(0.0)],
        vec![Float(-90.0)],
        vec![String("fast".into())],
    ] {
        r.send(&msg("/osmt/tempo", args));
    }
    r.assert_nothing_before_sentinel();
}

#[test]
fn section_tempo_takes_a_bpm() {
    // FR-30, v0.5.
    let r = rig();
    use OscType::*;
    r.send(&msg("/osmt/tempo/section", vec![Float(124.0)]));
    assert_eq!(r.next().command, RemoteCommand::SectionTempo(124.0));
    for args in [
        vec![],
        vec![Int(0)],
        vec![Float(-5.0)],
        vec![String("x".into())],
    ] {
        r.send(&msg("/osmt/tempo/section", args));
    }
    r.assert_nothing_before_sentinel();
}

#[test]
fn button_releases_are_ignored() {
    let r = rig();
    for addr in [
        "/osmt/splice",
        "/osmt/marker",
        "/osmt/record",
        "/osmt/loop",
        "/osmt/go",
        "/osmt/tap",
        "/osmt/click/on",
        "/osmt/click/off",
    ] {
        r.send(&msg(addr, vec![OscType::Float(0.0)]));
        r.send(&msg(addr, vec![OscType::Int(0)]));
    }
    r.assert_nothing_before_sentinel();
}

#[test]
fn markers_with_and_without_a_name() {
    let r = rig();
    r.send(&msg("/osmt/marker", vec![OscType::String("Song 3".into())]));
    r.send(&msg("/osmt/marker", vec![]));
    assert_eq!(
        r.next().command,
        RemoteCommand::AddMarker(Some("Song 3".into()))
    );
    assert_eq!(r.next().command, RemoteCommand::AddMarker(None));
}

#[test]
fn bundles_give_every_command_in_order() {
    let r = rig();
    r.send(&OscPacket::Bundle(OscBundle {
        timetag: OscTime::from((0, 1)),
        content: vec![
            msg("/osmt/splice", vec![]),
            OscPacket::Bundle(OscBundle {
                timetag: OscTime::from((0, 1)),
                content: vec![msg("/osmt/marker", vec![OscType::String("B".into())])],
            }),
        ],
    }));
    assert_eq!(r.next().command, RemoteCommand::Splice);
    assert_eq!(r.next().command, RemoteCommand::AddMarker(Some("B".into())));
}

#[test]
fn garbage_and_unknown_addresses_are_ignored_and_the_server_keeps_going() {
    let r = rig();
    r.send_raw(b"hello, not OSC");
    r.send_raw(&[0u8; 3]);
    r.send_raw(&[]);
    r.send(&msg("/osmt/selfdestruct", vec![]));
    r.send(&msg("/other/app/play", vec![]));
    r.assert_nothing_before_sentinel();
}

#[test]
fn stop_recording_needs_the_confirming_one() {
    let r = rig();
    // No argument, or a wrong value: no command, and a message back.
    for args in [vec![], vec![OscType::Int(2)]] {
        r.send(&msg("/osmt/record/stop", args));
        let reply = r.reply().expect("no reply to an unconfirmed stop");
        assert_eq!(
            arg(&reply, "/osmt/status/message"),
            [OscType::String(STOP_NEEDS_CONFIRM.into())]
        );
    }
    // A button release (0): ignored without a message.
    r.send(&msg("/osmt/record/stop", vec![OscType::Float(0.0)]));
    r.assert_nothing_before_sentinel();
    assert!(r.reply().is_none(), "a release must not get a reply");
    // Confirmed, as int and as float.
    for one in [OscType::Int(1), OscType::Float(1.0)] {
        r.send(&msg("/osmt/record/stop", vec![one]));
        assert_eq!(r.next().command, RemoteCommand::StopRecording);
    }
}

#[test]
fn schedule_skip_needs_the_one() {
    let r = rig();
    // No argument, a release or another value: nothing (FR-46).
    for args in [vec![], vec![OscType::Int(0)], vec![OscType::Int(2)]] {
        r.send(&msg("/osmt/schedule/skip", args));
    }
    r.assert_nothing_before_sentinel();
    r.send(&msg("/osmt/schedule/skip", vec![OscType::Int(1)]));
    assert_eq!(r.next().command, RemoteCommand::ScheduleSkip);
}

#[test]
fn status_reply_matches_the_board() {
    let r = rig();
    r.board.set(RemoteStatus {
        mode: TransportMode::Recording,
        position: 754.5,
        take: Some(3),
        recording_time: Some(46.0),
        auto_markers: true,
        disk_time_left: Some(3600.0),
        backup: BackupStatus::Behind,
        backup_disk_time_left: Some(1800.0),
        dropouts: 2,
        looping: true,
        show: "Riverside Hall".into(),
        setlist: SetlistStatus {
            songs: vec!["Opener".into(), "Ballad".into()],
            current: Some("Opener".into()),
            next: Some("Ballad".into()),
            next_number: Some(2),
            next_picked: false,
            waiting_for_go: true,
            song_time: Some(30.0),
            song_target: Some(245.0),
            ahead: Some(-80.0),
            pacing: "1:20 behind".into(),
            bpm: Some(128.0),
            tapped_bpm: Some(126.5),
            click: true,
            click_bpm: Some(128.0),
            click_available: true,
        },
        markers: vec![
            MarkerStatus {
                name: "Opener".into(),
                time: 18.0,
                ..MarkerStatus::default()
            },
            MarkerStatus {
                name: "Ballad".into(),
                time: 106.0,
                ..MarkerStatus::default()
            },
        ],
        section: Some(MarkerStatus {
            id: 2,
            name: "Ballad".into(),
            time: 106.0,
            bpm: Some(72.0),
            time_sig: Some([6, 8]),
        }),
        last_marker: None,
        message: Some(RemoteMessage {
            id: 7,
            text: "Record refused: arm at least one track.".into(),
        }),
        clock: osmt_remote::ClockStatus::default(),
        preflight: osmt_remote::PreflightStatus::default(),
        schedule: osmt_remote::ScheduleStatus::default(),
    });
    r.send(&msg("/osmt/status", vec![]));
    let s = r.reply().expect("no status reply");
    use OscType::*;
    assert_eq!(arg(&s, "/osmt/status/mode"), [String("recording".into())]);
    assert_eq!(arg(&s, "/osmt/status/position"), [Float(754.5)]);
    assert_eq!(arg(&s, "/osmt/status/take"), [Int(3)]);
    assert_eq!(arg(&s, "/osmt/status/recording"), [Float(46.0)]);
    assert_eq!(arg(&s, "/osmt/status/disk"), [Float(3600.0)]);
    assert_eq!(arg(&s, "/osmt/status/backup"), [String("behind".into())]);
    assert_eq!(arg(&s, "/osmt/status/backupdisk"), [Float(1800.0)]);
    assert_eq!(arg(&s, "/osmt/status/dropouts"), [Int(2)]);
    assert_eq!(arg(&s, "/osmt/status/loop"), [Int(1)]);
    assert_eq!(arg(&s, "/osmt/status/automark"), [Int(1)]);
    assert_eq!(
        arg(&s, "/osmt/status/show"),
        [String("Riverside Hall".into())]
    );
    assert_eq!(
        arg(&s, "/osmt/status/message"),
        [String("Record refused: arm at least one track.".into())]
    );
    assert_eq!(arg(&s, "/osmt/status/song"), [String("Opener".into())]);
    assert_eq!(arg(&s, "/osmt/status/next"), [String("Ballad".into())]);
    assert_eq!(arg(&s, "/osmt/status/songtime"), [Float(30.0)]);
    assert_eq!(arg(&s, "/osmt/status/target"), [Float(245.0)]);
    assert_eq!(arg(&s, "/osmt/status/ahead"), [Float(-80.0)]);
    assert_eq!(
        arg(&s, "/osmt/status/pacing"),
        [String("1:20 behind".into())]
    );
    assert_eq!(arg(&s, "/osmt/status/bpm"), [Float(128.0)]);
    assert_eq!(arg(&s, "/osmt/status/tap"), [Float(126.5)]);
    assert_eq!(arg(&s, "/osmt/status/click"), [Int(1)]);
    assert_eq!(arg(&s, "/osmt/status/clicktempo"), [Float(128.0)]);
    assert_eq!(arg(&s, "/osmt/status/waitgo"), [Int(1)]);
    assert_eq!(
        arg(&s, "/osmt/status/section"),
        [String("Ballad".into()), Float(72.0), String("6/8".into())]
    );
    assert_eq!(arg(&s, "/osmt/status/markers"), [Int(2)]);
    let markers: Vec<_> = s
        .iter()
        .filter(|m| m.addr == "/osmt/status/marker")
        .map(|m| m.args.clone())
        .collect();
    assert_eq!(
        markers,
        [
            vec![Int(1), String("Opener".into()), Float(18.0)],
            vec![Int(2), String("Ballad".into()), Float(106.0)],
        ]
    );
    // Unknowns are explicit: no take 0, disk -1.
    r.board.set(RemoteStatus::default());
    r.send(&msg("/osmt/status", vec![]));
    let s = r.reply().unwrap();
    assert_eq!(arg(&s, "/osmt/status/mode"), [String("stopped".into())]);
    assert_eq!(arg(&s, "/osmt/status/take"), [Int(0)]);
    assert_eq!(arg(&s, "/osmt/status/disk"), [Float(-1.0)]);
    assert_eq!(arg(&s, "/osmt/status/backup"), [String("off".into())]);
    assert_eq!(arg(&s, "/osmt/status/backupdisk"), [Float(-1.0)]);
    assert_eq!(arg(&s, "/osmt/status/song"), [String("".into())]);
    assert_eq!(arg(&s, "/osmt/status/target"), [Float(-1.0)]);
    assert_eq!(arg(&s, "/osmt/status/tap"), [Float(-1.0)]);
    assert_eq!(arg(&s, "/osmt/status/click"), [Int(0)]);
    assert_eq!(arg(&s, "/osmt/status/clicktempo"), [Float(-1.0)]);
    assert_eq!(
        arg(&s, "/osmt/status/message"),
        [String(std::string::String::new())]
    );
    // Status queries are not commands.
    r.assert_nothing_before_sentinel();
}

#[test]
fn subscriptions_send_updates_and_end() {
    let r = rig_with(OscConfig {
        subscription: Duration::from_millis(400),
        update_interval: Duration::from_millis(25),
        ..local()
    });
    r.board.update(|s| s.position = 1.0);
    let t0 = Instant::now();
    r.send(&msg("/osmt/subscribe", vec![]));
    // The first reply comes at once; later ones follow board changes.
    let first = r.reply().expect("no first update");
    assert_eq!(arg(&first, "/osmt/status/position"), [OscType::Float(1.0)]);
    r.board.update(|s| s.position = 2.0);
    let mut saw_change = false;
    while t0.elapsed() < Duration::from_millis(300) {
        if let Some(u) = r.reply() {
            saw_change |= arg(&u, "/osmt/status/position") == [OscType::Float(2.0)];
        }
    }
    assert!(saw_change, "updates did not follow the board");
    // After the subscription ends, the updates stop.
    std::thread::sleep(Duration::from_millis(700));
    let mut buf = [0u8; 65_536];
    r.client.set_nonblocking(true).unwrap();
    while r.client.recv_from(&mut buf).is_ok() {} // drain what was already sent
    r.client.set_nonblocking(false).unwrap();
    let quiet_from = Instant::now();
    while quiet_from.elapsed() < Duration::from_millis(500) {
        if r.client.recv_from(&mut buf).is_ok() {
            panic!("update after the subscription ended");
        }
    }
}

#[test]
fn dropping_the_server_frees_the_port() {
    let r = rig();
    let addr: SocketAddr = r.server.local_addr();
    drop(r);
    UdpSocket::bind(addr).expect("port still in use after drop");
}

#[test]
fn a_port_in_use_is_reported() {
    let taken = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (tx, _rx) = unbounded();
    let err = OscServer::start(
        &OscConfig {
            port: taken.local_addr().unwrap().port(),
            ..local()
        },
        tx,
        StatusBoard::new(),
        Arc::new(|| {}),
    )
    .unwrap_err();
    assert!(err.to_string().contains("cannot listen on"), "{err}");
}
