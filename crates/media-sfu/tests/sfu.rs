//! End-to-end checks for the embedded `str0m` SFU.
//!
//! Two real, full-agent [`Rtc`] clients talk to the SFU over loopback UDP. ICE,
//! DTLS and SRTP are driven for real, and the SDP offer/answer dance goes
//! through [`SfuCommand`]/[`SfuEvent`] the same way the server relays it over
//! the WebSocket. The tests cover forwarding (audio and video, never echoed to
//! the sender), the participant snapshots and room teardown.

use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use messeger_media_sfu::sfu::{RoomAccess, SdpKind, SfuCommand, SfuConfig, SfuEvent, SfuHandle};
use str0m::change::SdpOffer;
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::sync::mpsc::Receiver;

const CHAT: &str = "sfu-test-room";
/// Wall-clock slice of one pump iteration. Loopback delivers in well under this.
const STEP: Duration = Duration::from_millis(3);
/// Generous upper bound: DTLS + two renegotiations on loopback take ~100 ms.
const TIMEOUT: Duration = Duration::from_secs(20);

const AUDIO_FRAME: &[u8] = &[1u8; 80];
/// A 5000-byte VP8 frame is fragmented into several RTP packets; this is the
/// exact payload str0m's own `color-space` test uses to produce `MediaData`.
const VIDEO_FRAME: &[u8] = &[0xaa; 5000];

struct AllowEveryone;

impl RoomAccess for AllowEveryone {
    fn authorize(&self, _chat_id: &str, _user_id: &str) -> bool {
        true
    }
}

/// One browser device: a full ICE agent with its own UDP socket.
struct TestClient {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    /// m-line the client *sends* on (the SFU offered it as `RecvOnly`).
    audio_mid: Option<Mid>,
    camera_mid: Option<Mid>,
    /// Every `MediaAdded` seen so far (renegotiation adds forwarding m-lines).
    added: Vec<(Mid, MediaKind, Direction)>,
    /// Depayloaded frames received from the SFU.
    received: Vec<(Mid, Vec<u8>)>,
    /// Media clock origin. Frames are timestamped with the real elapsed time so
    /// the RTP timeline stays monotonic and matches the wallclock str0m gets.
    started: Instant,
    /// Set after the first audio frame so later ones are a continuation.
    sent_audio: bool,
}

impl TestClient {
    fn new() -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("bind a browser socket");
        socket
            .set_nonblocking(true)
            .expect("a browser socket must be non-blocking");
        let local = socket.local_addr().expect("browser local address");
        let mut rtc = Rtc::new(Instant::now());
        let candidate = Candidate::host(local, Protocol::Udp).expect("browser host candidate");
        assert!(
            rtc.add_local_candidate(candidate).is_some(),
            "the browser must advertise its loopback candidate"
        );
        Self {
            rtc,
            socket,
            local,
            audio_mid: None,
            camera_mid: None,
            added: Vec::new(),
            received: Vec::new(),
            started: Instant::now(),
            sent_audio: false,
        }
    }

    /// Answer an SFU offer. The answer carries the browser's local candidate.
    fn accept_offer(&mut self, sdp: &str) -> String {
        let offer = SdpOffer::from_sdp_string(sdp).expect("SFU produced a valid SDP offer");
        self.rtc
            .sdp_api()
            .accept_offer(offer)
            .expect("the browser accepts the SFU offer")
            .to_sdp_string()
    }

    /// Drive one round of the stack: transmit, timers, then drain the socket.
    fn pump(&mut self) {
        // str0m only builds the ICE checklist (and sends the first binding
        // requests) inside `handle_input(Input::Timeout(..))`. `poll_timeout`
        // reports `not_happening` until that first timeout, so every round must
        // advance the clock once even when no timer looks due.
        let mut fed_timeout = false;
        for _ in 0..1024 {
            match self.rtc.poll_output() {
                Ok(Output::Transmit(transmit)) => {
                    let _ = self
                        .socket
                        .send_to(&transmit.contents, transmit.destination);
                }
                Ok(Output::Timeout(_)) => {
                    if fed_timeout {
                        break;
                    }
                    fed_timeout = true;
                    if self
                        .rtc
                        .handle_input(Input::Timeout(Instant::now()))
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(Output::Event(event)) => self.record_event(event),
                Err(_) => break,
            }
        }

        let mut buf = [0u8; 2000];
        for _ in 0..256 {
            let Ok((len, source)) = self.socket.recv_from(&mut buf) else {
                break;
            };
            let now = Instant::now();
            let Ok(contents) = (&buf[..len]).try_into() else {
                continue;
            };
            let input = Input::Receive(
                now,
                Receive {
                    proto: Protocol::Udp,
                    source,
                    destination: self.local,
                    contents,
                },
            );
            if !self.rtc.accepts(&input) {
                continue;
            }
            if self.rtc.handle_input(input).is_err() {
                break;
            }
        }
    }

    fn record_event(&mut self, event: Event) {
        match event {
            Event::MediaAdded(added) => {
                if added.direction.is_sending() {
                    if added.kind.is_audio() && self.audio_mid.is_none() {
                        self.audio_mid = Some(added.mid);
                    }
                    if added.kind.is_video() && self.camera_mid.is_none() {
                        self.camera_mid = Some(added.mid);
                    }
                }
                self.added.push((added.mid, added.kind, added.direction));
            }
            Event::MediaData(data) => {
                self.received.push((data.mid, data.data.to_vec()));
            }
            _ => {}
        }
    }

    /// Write one frame. The media time is the real elapsed time since the client
    /// started, so it is monotonic and never runs ahead of the wallclock.
    fn write_frame(&mut self, mid: Mid, codec: Codec, payload: &[u8], talkspurt: bool) {
        let Some(pt) = self
            .rtc
            .codec_config()
            .find(|params| params.spec().codec == codec)
            .map(|params| params.pt())
        else {
            return;
        };
        let wallclock = Instant::now();
        let time = MediaTime::from(wallclock.duration_since(self.started));
        let Some(writer) = self.rtc.writer(mid) else {
            return;
        };
        let _ = writer
            .start_of_talkspurt(talkspurt)
            .write(pt, wallclock, time, payload.to_vec());
    }

    fn send_audio(&mut self, payload: &[u8]) {
        let Some(mid) = self.audio_mid else {
            return;
        };
        let first = !self.sent_audio;
        self.write_frame(mid, Codec::Opus, payload, first);
        self.sent_audio = true;
    }

    fn send_video(&mut self, payload: &[u8]) {
        let Some(mid) = self.camera_mid else {
            return;
        };
        self.write_frame(mid, Codec::Vp8, payload, false);
    }

    fn frames_equal_to(&self, payload: &[u8]) -> usize {
        self.received
            .iter()
            .filter(|(_, data)| data.as_slice() == payload)
            .count()
    }
}

struct Harness {
    sfu: SfuHandle,
    events: Receiver<SfuEvent>,
    clients: HashMap<&'static str, TestClient>,
    /// `(sessions, display names)` of every `Participants` snapshot.
    participants: Vec<(Vec<String>, Vec<String>)>,
    /// Session lists of every `Ended` notification.
    ended: Vec<Vec<String>>,
    stopped: Vec<String>,
}

#[test]
fn wave3c_session_end() {
    let mut h = Harness::new();
    h.add_client("one");
    h.add_client("two");
    h.join("one", "alice");
    h.join("two", "bob");
    assert!(
        h.run_until(Instant::now() + TIMEOUT, |h| h.sfu.participants(CHAT).len()
            == 2)
    );
    h.sfu.kick_user(CHAT, "alice");
    assert!(
        h.run_until(Instant::now() + TIMEOUT, |h| h.sfu.participants(CHAT).len()
            == 1)
    );
    assert!(h.run_until(Instant::now() + TIMEOUT, |h| !h.stopped.is_empty()));
    assert_eq!(h.stopped, ["one"]);
    assert!(h.ended.is_empty(), "a kick must not end the room");
}

impl Harness {
    fn new() -> Self {
        let (outbound, events) = tokio::sync::mpsc::channel(512);
        let config = SfuConfig::new("127.0.0.1:0".parse().expect("loopback bind address"));
        let sfu =
            SfuHandle::prepare(config, Arc::new(AllowEveryone), outbound).expect("prepare the SFU");
        sfu.spawn();
        Self {
            sfu,
            events,
            clients: HashMap::new(),
            participants: Vec::new(),
            ended: Vec::new(),
            stopped: Vec::new(),
        }
    }

    fn add_client(&mut self, session: &'static str) {
        self.clients.insert(session, TestClient::new());
    }

    fn join(&self, session: &str, user: &str) {
        self.join_with_admission(session, user, messeger_media_sfu::sfu::Admission::Compatible);
    }

    fn join_protected(&self, session: &str, user: &str) {
        self.join_with_admission(
            session,
            user,
            messeger_media_sfu::sfu::Admission::Protected("test-challenge".to_string()),
        );
    }

    fn join_with_admission(
        &self,
        session: &str,
        user: &str,
        admission: messeger_media_sfu::sfu::Admission,
    ) {
        let sent = self.sfu.send(SfuCommand::Join {
            admission,
            chat_id: CHAT.to_string(),
            session_id: session.to_string(),
            user_id: user.to_string(),
            device_id: format!("{session}-device"),
            display_name: user.to_string(),
        });
        assert!(sent, "the SFU worker must accept {session}");
    }

    fn leave(&self, session: &str) {
        let sent = self.sfu.send(SfuCommand::Leave {
            chat_id: CHAT.to_string(),
            session_id: session.to_string(),
        });
        assert!(sent, "the SFU worker must accept the leave of {session}");
    }

    /// Route SFU events to their clients, then drive every client one round.
    fn pump(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                SfuEvent::Sdp {
                    session_id,
                    kind,
                    sdp,
                    ..
                } => match kind {
                    SdpKind::Offer => {
                        let client = self
                            .clients
                            .get_mut(session_id.as_str())
                            .unwrap_or_else(|| panic!("offer for unknown session {session_id}"));
                        let answer = client.accept_offer(&sdp);
                        assert!(
                            self.sfu.send(SfuCommand::Sdp {
                                chat_id: CHAT.to_string(),
                                session_id,
                                kind: SdpKind::Answer,
                                sdp: answer,
                            }),
                            "the SFU worker must accept an answer"
                        );
                    }
                    SdpKind::Answer => panic!("the SFU never answers in this flow"),
                },
                SfuEvent::Ice { .. } => {}
                SfuEvent::Participants {
                    sessions,
                    participants,
                    ..
                } => {
                    let names = participants
                        .into_iter()
                        .map(|participant| participant.display_name)
                        .collect();
                    self.participants.push((sessions, names));
                }
                SfuEvent::SessionEnded { session_id, .. } => self.stopped.push(session_id),
                SfuEvent::Ended { sessions, .. } => self.ended.push(sessions),
            }
        }

        for client in self.clients.values_mut() {
            client.pump();
        }
    }

    fn run_until(&mut self, deadline: Instant, mut done: impl FnMut(&Self) -> bool) -> bool {
        loop {
            self.pump();
            if done(self) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(STEP);
        }
    }

    fn wait_connected(&mut self) {
        let deadline = Instant::now() + TIMEOUT;
        let connected = self.run_until(deadline, |harness| {
            harness
                .clients
                .values()
                .all(|client| client.rtc.is_connected())
        });
        assert!(connected, "the browsers never completed ICE + DTLS");

        let ready = self.run_until(deadline, |harness| {
            harness
                .clients
                .values()
                .all(|client| client.audio_mid.is_some() && client.camera_mid.is_some())
        });
        assert!(ready, "the browsers never saw the SFU receive m-lines");
    }

    fn last_participants(&self) -> Option<&(Vec<String>, Vec<String>)> {
        self.participants.last()
    }

    /// Send audio from `session` until the other side received at least one frame.
    fn push_audio_until_forwarded(&mut self, session: &str, receiver: &str) {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some(client) = self.clients.get_mut(session) {
                client.send_audio(AUDIO_FRAME);
            }
            self.pump();
            let delivered = self
                .clients
                .get(receiver)
                .map(|client| client.frames_equal_to(AUDIO_FRAME) > 0)
                .unwrap_or(false);
            if delivered {
                return;
            }
            thread::sleep(STEP);
        }
        panic!("audio from {session} never reached {receiver}");
    }
}

#[test]
fn audio_and_video_are_forwarded_between_two_peers_without_echo() {
    let mut harness = Harness::new();
    harness.add_client("a");
    harness.add_client("b");
    harness.join("a", "alice");
    harness.join("b", "bob");
    harness.wait_connected();

    // Both joins must be reflected in a participant snapshot.
    let both = harness.run_until(Instant::now() + TIMEOUT, |harness| {
        harness
            .last_participants()
            .is_some_and(|(sessions, _)| sessions.len() == 2)
    });
    assert!(both, "participants never reported both peers");
    let (sessions, names) = harness.last_participants().expect("snapshot").clone();
    assert_eq!(sessions, ["a".to_string(), "b".to_string()]);
    assert_eq!(names, ["alice".to_string(), "bob".to_string()]);
    assert_eq!(harness.sfu.participants(CHAT).len(), 2);

    // A sends audio and video until B has both forwarded tracks.
    let deadline = Instant::now() + TIMEOUT;
    let mut audio_ok = false;
    let mut video_ok = false;
    while Instant::now() < deadline && !(audio_ok && video_ok) {
        if let Some(a) = harness.clients.get_mut("a") {
            a.send_audio(AUDIO_FRAME);
            a.send_video(VIDEO_FRAME);
        }
        harness.pump();
        if let Some(b) = harness.clients.get("b") {
            audio_ok = b.frames_equal_to(AUDIO_FRAME) > 0;
            video_ok = b.frames_equal_to(VIDEO_FRAME) > 0;
        }
        thread::sleep(STEP);
    }
    assert!(audio_ok, "audio was never forwarded to the second peer");
    assert!(video_ok, "video was never forwarded to the second peer");

    let b = harness.clients.get("b").expect("b");
    let audio_mid = b
        .received
        .iter()
        .find(|(_, data)| data.as_slice() == AUDIO_FRAME)
        .map(|(mid, _)| *mid)
        .expect("an audio frame at b");
    let video_mid = b
        .received
        .iter()
        .find(|(_, data)| data.as_slice() == VIDEO_FRAME)
        .map(|(mid, _)| *mid)
        .expect("a video frame at b");
    assert_ne!(
        audio_mid, video_mid,
        "forwarded audio and video must use their own m-lines"
    );
    // The forwarding m-lines are the ones the SFU created, not the ones B sends on.
    assert!(b
        .added
        .iter()
        .any(|(mid, kind, _)| *mid == audio_mid && kind.is_audio()));
    assert!(b
        .added
        .iter()
        .any(|(mid, kind, _)| *mid == video_mid && kind.is_video()));

    // The sender never receives its own media back.
    let a = harness.clients.get("a").expect("a");
    assert_eq!(
        a.frames_equal_to(AUDIO_FRAME),
        0,
        "audio echoed to the source"
    );
    assert_eq!(
        a.frames_equal_to(VIDEO_FRAME),
        0,
        "video echoed to the source"
    );
    assert!(
        a.received.is_empty(),
        "the source peer received {} unexpected frames",
        a.received.len()
    );
}

/// Opaque `svyaz-frame-1` wire bytes (version/flags, key id, counter, body and
/// tag). These are transport fixtures, not plaintext or decryptable test media.
/// Opus keeps its one-byte TOC clear; VP8 keeps its three-byte inter-frame tag.
const PROTECTED_OPUS_FRAME: &[u8] = &[
    0xf8, 1, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 9, 0, 0x31, 0x9a, 0x07, 0xc2,
    0x55, 0x81, 0x14, 0x66, 0xa0, 0x0d, 0xf1, 0x3b, 0x72, 0x89, 0x4e, 0x10, 0xac, 0x33,
    0x58, 0x91, 0xdf, 0x20, 0x44, 0x6a, 0x8b, 0x2d, 0xe7, 0x05, 0x3f, 0x99, 0x61, 0xb4,
];
const PROTECTED_VP8_FRAME: &[u8] = &[
    0x01, 0x00, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 10, 0x8d, 0x26,
    0x73, 0x4c, 0xa1, 0x09, 0xee, 0x51, 0x37, 0xc0, 0x62, 0x9b, 0x15, 0x84, 0x2a, 0x6f,
    0x90, 0x3d, 0x11, 0xe5, 0x7b, 0x48, 0xc3, 0x0a, 0x5e, 0x99, 0x24, 0xd7, 0x60, 0x1f,
];

#[test]
fn protected_mode_forwards_opaque_opus_and_vp8_wire_frames_byte_for_byte() {
    let mut harness = Harness::new();
    harness.add_client("a");
    harness.add_client("b");
    harness.join_protected("a", "alice");
    harness.join_protected("b", "bob");
    harness.wait_connected();

    let deadline = Instant::now() + TIMEOUT;
    let mut audio_ok = false;
    let mut video_ok = false;
    while Instant::now() < deadline && !(audio_ok && video_ok) {
        if let Some(a) = harness.clients.get_mut("a") {
            a.send_audio(PROTECTED_OPUS_FRAME);
            a.send_video(PROTECTED_VP8_FRAME);
        }
        harness.pump();
        if let Some(b) = harness.clients.get("b") {
            audio_ok = b.frames_equal_to(PROTECTED_OPUS_FRAME) > 0;
            video_ok = b.frames_equal_to(PROTECTED_VP8_FRAME) > 0;
        }
        thread::sleep(STEP);
    }
    assert!(audio_ok, "protected Opus wire bytes were not forwarded intact");
    assert!(video_ok, "protected VP8 wire bytes were not forwarded intact");

    // The protected profile must offer exactly the codecs with an ADR wire
    // profile; unsupported codecs must not be negotiated.
    for session in ["a", "b"] {
        let client = harness.clients.get(session).expect("test client");
        let codecs: Vec<_> = client
            .rtc
            .codec_config()
            .map(|params| params.spec().codec)
            .collect();
        assert!(codecs.contains(&Codec::Opus), "protected audio must negotiate Opus");
        assert!(codecs.contains(&Codec::Vp8), "protected video must negotiate VP8");
        assert_eq!(
            codecs.len(),
            2,
            "protected mode must not negotiate codecs without a frame profile"
        );
    }

    let a = harness.clients.get("a").expect("source client");
    assert!(a.received.is_empty(), "protected frames echoed to their source");
}

#[test]
fn leaving_peer_stops_forwarding_and_the_last_leaver_ends_the_room() {
    let mut harness = Harness::new();
    harness.add_client("a");
    harness.add_client("b");
    harness.join("a", "alice");
    harness.join("b", "bob");
    harness.wait_connected();
    harness.push_audio_until_forwarded("a", "b");

    // A is gone: the room snapshot must drop it and its tracks must stop.
    harness.leave("a");
    let updated = harness.run_until(Instant::now() + TIMEOUT, |harness| {
        harness
            .last_participants()
            .is_some_and(|(sessions, _)| sessions.as_slice() == ["b".to_string()])
    });
    assert!(updated, "participants did not drop the departed peer");
    assert_eq!(harness.sfu.participants(CHAT).len(), 1);

    // Let in-flight datagrams drain before sampling the count.
    harness.pump();
    thread::sleep(Duration::from_millis(100));
    harness.pump();
    let after_leave = harness.clients.get("b").expect("b").received.len();

    // A is no longer a member, so its datagrams must be dropped by the SFU.
    let settle = Instant::now() + Duration::from_secs(2);
    while Instant::now() < settle {
        if let Some(a) = harness.clients.get_mut("a") {
            a.send_audio(AUDIO_FRAME);
        }
        harness.pump();
        thread::sleep(STEP);
    }
    let b = harness.clients.get("b").expect("b");
    assert_eq!(
        b.received.len(),
        after_leave,
        "the SFU forwarded media of a peer that left the room"
    );

    // B was the last participant: leaving must end the room.
    harness.leave("b");
    let ended = harness.run_until(Instant::now() + TIMEOUT, |harness| {
        !harness.ended.is_empty()
    });
    assert!(ended, "the room never ended after the last peer left");
    assert_eq!(
        harness.ended.last().expect("an Ended event").as_slice(),
        ["b".to_string()]
    );
    assert!(
        harness.sfu.participants(CHAT).is_empty(),
        "a finished room must have no participants"
    );
    assert!(
        harness.sfu.room(CHAT).is_none(),
        "the room snapshot must be gone"
    );
}
