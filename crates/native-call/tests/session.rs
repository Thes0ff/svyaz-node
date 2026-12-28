//! End-to-end checks for [`NativeCallSession`] against a real `str0m` stack.
//!
//! Both tests drive the whole media plane: the mock audio backend's 220 Hz tone
//! is encoded by the audio engine, written onto the negotiated Opus m-line,
//! decrypted by the peer, mixed and pushed into the peer's playback buffer.
//! The direct test is a 1-on-1 call; the second one joins two participants to
//! the real embedded SFU and asserts forwarding without echo.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use messeger_audio_engine::{AudioEngine, MockBackend};
use messeger_media_sfu::sfu::{
    RoomAccess, SdpKind as SfuSdpKind, SfuCommand, SfuConfig, SfuEvent, SfuHandle,
};
use messeger_native_call::session::{
    CallMode, NativeCallConfig, NativeCallEvent, NativeCallSession, SdpKind,
};

const TIMEOUT: Duration = Duration::from_secs(20);
const STEP: Duration = Duration::from_millis(5);
const CHAT: &str = "native-call-test";

fn engine() -> Arc<AudioEngine> {
    Arc::new(AudioEngine::with_backend(Arc::new(MockBackend::new())))
}

/// Thread-safe log of the events a session emits.
#[derive(Default)]
struct Events {
    items: Mutex<Vec<NativeCallEvent>>,
}

impl Events {
    fn sink(self: &Arc<Self>) -> Arc<dyn Fn(NativeCallEvent) + Send + Sync + 'static> {
        let log = Arc::clone(self);
        Arc::new(move |event| {
            if let Ok(mut items) = log.items.lock() {
                items.push(event);
            }
        })
    }

    fn take_sdp(&self, kind: SdpKind) -> Option<String> {
        let mut items = self.items.lock().expect("event log");
        let index = items.iter().position(
            |event| matches!(event, NativeCallEvent::LocalSdp { kind: k, .. } if *k == kind),
        )?;
        match items.remove(index) {
            NativeCallEvent::LocalSdp { sdp, .. } => Some(sdp),
            _ => None,
        }
    }

    fn drain_answers(&self) -> Vec<String> {
        let mut answers = Vec::new();
        while let Some(sdp) = self.take_sdp(SdpKind::Answer) {
            answers.push(sdp);
        }
        answers
    }

    fn errors(&self) -> Vec<String> {
        let items = self.items.lock().expect("event log");
        items
            .iter()
            .filter_map(|event| match event {
                NativeCallEvent::Error(message) => Some(message.clone()),
                _ => None,
            })
            .collect()
    }
}

fn wait_until(mut done: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        thread::sleep(STEP);
    }
    done()
}

fn wait_for_sdp(events: &Events, kind: SdpKind) -> String {
    let mut found = None;
    let ok = wait_until(
        || {
            found = events.take_sdp(kind);
            found.is_some()
        },
        TIMEOUT,
    );
    assert!(ok, "no {kind:?} SDP was produced");
    found.expect("SDP")
}

#[test]
fn e2e_direct_loopback() {
    let events_a = Arc::new(Events::default());
    let events_b = Arc::new(Events::default());

    let a = NativeCallSession::start(
        NativeCallConfig::loopback(CallMode::PeerOfferer),
        engine(),
        events_a.sink(),
    )
    .expect("caller starts");
    let b = NativeCallSession::start(
        NativeCallConfig::loopback(CallMode::PeerAnswerer),
        engine(),
        events_b.sink(),
    )
    .expect("callee starts");

    // Offer/answer over the same path the WebSocket will use on step 3Б-2.
    let offer = wait_for_sdp(&events_a, SdpKind::Offer);
    b.apply_remote_sdp(SdpKind::Offer, offer)
        .expect("callee accepts the offer");
    let answer = wait_for_sdp(&events_b, SdpKind::Answer);
    a.apply_remote_sdp(SdpKind::Answer, answer)
        .expect("caller accepts the answer");

    assert!(
        wait_until(|| a.is_connected() && b.is_connected(), TIMEOUT),
        "ICE/DTLS never completed: a={:?} b={:?}",
        a.ice_state(),
        b.ice_state()
    );
    assert!(
        events_a.errors().is_empty() && events_b.errors().is_empty(),
        "session errors: {:?} {:?}",
        events_a.errors(),
        events_b.errors()
    );

    // The mock capture tone must arrive at the callee's playback buffer.
    assert!(
        wait_until(|| b.peak_incoming_rms() > 0.0, TIMEOUT),
        "no audio reached the callee (peak {})",
        b.peak_incoming_rms()
    );
    assert!(b.peak_incoming_rms() > 0.001, "callee audio is silent");

    b.set_volume(None, 0);
    assert!(wait_until(|| b.incoming_rms() == 0.0, TIMEOUT));
    b.set_volume(None, 100);
    assert!(wait_until(|| b.incoming_rms() > 0.001, TIMEOUT));

    // Muting the caller must silence the callee's playback.
    a.set_muted(true);
    assert!(
        wait_until(|| b.incoming_rms() < 0.005, TIMEOUT),
        "muted caller still plays out (rms {})",
        b.incoming_rms()
    );

    a.stop();
    b.stop();
    // Stopping twice must be a no-op (window close calls it after the UI did).
    a.stop();
    b.stop();
}

struct AllowEveryone;

impl RoomAccess for AllowEveryone {
    fn authorize(&self, _chat_id: &str, _user_id: &str) -> bool {
        true
    }
}

struct Peer {
    session_id: String,
    session: NativeCallSession,
    events: Arc<Events>,
}

/// Route SFU offers to the sessions and session answers back to the SFU.
fn pump_sfu(
    sfu: &SfuHandle,
    sfu_events: &mut tokio::sync::mpsc::Receiver<SfuEvent>,
    peers: &mut [Peer],
) {
    while let Ok(event) = sfu_events.try_recv() {
        if let SfuEvent::Sdp {
            session_id,
            kind: SfuSdpKind::Offer,
            sdp,
            ..
        } = event
        {
            let peer = peers
                .iter()
                .find(|peer| peer.session_id == session_id)
                .expect("offer for a known participant");
            peer.session
                .apply_remote_sdp(SdpKind::Offer, sdp)
                .expect("participant accepts the SFU offer");
        }
    }
    for peer in peers.iter() {
        for sdp in peer.events.drain_answers() {
            let sent = sfu.send(SfuCommand::Sdp {
                chat_id: CHAT.to_owned(),
                session_id: peer.session_id.clone(),
                kind: SfuSdpKind::Answer,
                sdp,
            });
            assert!(sent, "the SFU accepts an answer");
        }
    }
}

#[test]
fn e2e_sfu_audio() {
    let (outbound, mut sfu_events) = tokio::sync::mpsc::channel(512);
    let config = SfuConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)));
    let sfu = SfuHandle::prepare(config, Arc::new(AllowEveryone), outbound).expect("SFU prepares");
    sfu.spawn();

    let mut peers = Vec::new();
    for (index, session_id) in ["a", "b"].into_iter().enumerate() {
        let events = Arc::new(Events::default());
        let session = NativeCallSession::start(
            NativeCallConfig::loopback(CallMode::SfuParticipant),
            engine(),
            events.sink(),
        )
        .expect("participant starts");
        if index == 1 {
            // The second participant never speaks, so anything arriving at the
            // first one can only be an echo of its own media.
            session.set_muted(true);
        }
        let joined = sfu.send(SfuCommand::Join {
            admission: messeger_media_sfu::sfu::Admission::Compatible,
            chat_id: CHAT.to_owned(),
            session_id: session_id.to_owned(),
            user_id: format!("user-{session_id}"),
            device_id: format!("device-{session_id}"),
            display_name: format!("user-{session_id}"),
        });
        assert!(joined, "the SFU accepts {session_id}");
        peers.push(Peer {
            session_id: session_id.to_owned(),
            session,
            events,
        });
    }

    let deadline = Instant::now() + TIMEOUT;
    let mut connected = false;
    while Instant::now() < deadline {
        pump_sfu(&sfu, &mut sfu_events, &mut peers);
        if peers.iter().all(|peer| peer.session.is_connected()) {
            connected = true;
            break;
        }
        thread::sleep(STEP);
    }
    assert!(
        connected,
        "participants never connected: {:?} {:?}",
        peers[0].session.ice_state(),
        peers[1].session.ice_state()
    );

    // A speaks, B listens.
    let deadline = Instant::now() + TIMEOUT;
    let mut heard = false;
    while Instant::now() < deadline {
        pump_sfu(&sfu, &mut sfu_events, &mut peers);
        if peers[1].session.peak_incoming_rms() > 0.0 {
            heard = true;
            break;
        }
        thread::sleep(STEP);
    }
    assert!(
        heard,
        "audio was not forwarded to the second participant (peak {})",
        peers[1].session.peak_incoming_rms()
    );
    assert!(peers[1].session.peak_incoming_rms() > 0.001);

    // The first join on this fresh SFU is peer 1 (msid svyaz-1).
    let listener = &peers[1].session;
    listener.set_volume(Some(1), 0);
    assert!(wait_until(|| listener.incoming_rms() == 0.0, TIMEOUT));
    listener.set_volume(Some(1), 200);
    assert!(wait_until(|| listener.incoming_rms() > 0.001, TIMEOUT));

    // Keep pumping while A streams: the SFU must never echo it back.
    let settle = Instant::now() + Duration::from_secs(2);
    while Instant::now() < settle {
        pump_sfu(&sfu, &mut sfu_events, &mut peers);
        thread::sleep(STEP);
    }
    assert_eq!(
        peers[0].session.peak_incoming_rms(),
        0.0,
        "the SFU echoed the sender's own audio"
    );
    assert!(
        peers.iter().all(|peer| peer.events.errors().is_empty()),
        "session errors: {:?}",
        peers
            .iter()
            .map(|peer| peer.events.errors())
            .collect::<Vec<_>>()
    );

    for peer in &peers {
        peer.session.stop();
    }
    sfu.send(SfuCommand::Leave {
        chat_id: CHAT.to_owned(),
        session_id: "a".to_owned(),
    });
    sfu.send(SfuCommand::Leave {
        chat_id: CHAT.to_owned(),
        session_id: "b".to_owned(),
    });
}
