//! `str0m` based selective forwarding unit for group calls.
//!
//! One UDP socket serves every participant of every room. Incoming datagrams are
//! demultiplexed by `Rtc::accepts` (ICE ufrag + nominated address), exactly like
//! the `str0m` `chat` example. The SFU is always the ICE-Lite side; every browser
//! device is a full ICE peer.
//!
//! Signalling is not part of this module: media never touches the WebSocket. The
//! worker talks to the server through two channels:
//!
//! * [`SfuCommand`] in — join / SDP / ICE / mute-state / leave;
//! * [`SfuEvent`] out — SDP offers and answers, trickle ICE, participant
//!   snapshots and room-end notifications. The server turns those into the
//!   `group_call_*` `ServerEvent`s and routes them to the right socket.
//!
//! The session id (one WebSocket connection) is the participant identity, so one
//! account can join the same room from several devices.
//!
//! ## Negotiation model
//!
//! The SFU offers first. On join it creates three `RecvOnly` m-lines (audio,
//! camera, screen) tagged with the `msid` track ids `audio` / `camera` /
//! `screen`. The browser answers; all its outgoing media lands on those m-lines.
//!
//! Forwarding is triggered by the *first* RTP frame of a source track (not by
//! join), so an idle camera never costs an m-line on other peers. When a track
//! goes live the SFU adds a `SendOnly` m-line to every other participant and
//! sends a new offer. Offers are serialized per peer because `str0m` allows only
//! one pending offer at a time; desired changes are re-derived after each answer.
//!
//! A keyframe (PLI) is requested from the source when a forward becomes usable
//! and when a gap in the RTP sequence is detected, throttled to one request per
//! second per track.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use messeger_shared::GroupCallParticipant;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::config::DtlsCert;
use str0m::media::{Direction, KeyframeRequestKind, MediaData, MediaKind, Mid, Rid};
use str0m::net::Protocol;
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use thiserror::Error;
use tokio::net::UdpSocket;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tracing::{debug, info, warn};

/// Upper bound of participants (devices) per room.
pub const SFU_MAX_PARTICIPANTS: usize = 16;
/// Upper bound of concurrent active rooms across the whole SFU.
pub const SFU_MAX_ROOMS: usize = 64;
/// Upper bound of total concurrent participants (devices) across the whole SFU.
pub const SFU_MAX_TOTAL_PEERS: usize = 256;

/// A media source that never connects is dropped after this long.
const JOIN_TIMEOUT: Duration = Duration::from_secs(60);
/// Minimum spacing between keyframe requests for one source track.
const KEYFRAME_INTERVAL: Duration = Duration::from_secs(1);
/// Rotate the ephemeral self-signed DTLS certificate (valid 30 days in str0m)
/// once it reaches half its lifetime so long-running servers never serve an
/// expired certificate.
const DTLS_CERT_ROTATE_AFTER: Duration = Duration::from_secs(15 * 24 * 60 * 60);
/// Maximum spacing between timer sweeps when at least one peer is active.
const ACTIVE_POLL_CAP: Duration = Duration::from_millis(20);
/// Maximum UDP datagrams drained per readiness wakeup before re-polling peers.
const MAX_DATAGRAMS_PER_TURN: usize = 64;
/// Largest datagram accepted on the shared socket.
const MAX_DATAGRAM: usize = 2000;

#[derive(Debug, Error)]
pub enum SfuError {
    #[error("sfu socket: {0}")]
    Io(#[from] std::io::Error),
    #[error("sfu candidate: {0}")]
    Candidate(String),
    #[error("dtls certificate generation is unavailable in this crypto provider")]
    NoCertificate,
}

/// Optional in-memory access hook invoked on the SFU worker thread.
///
/// Must stay strictly non-blocking (never perform SQLite or network I/O on the
/// media thread; room membership and channel-flag checks happen in the server
/// API layer before queueing [`SfuCommand::Join`]).
pub trait RoomAccess: Send + Sync {
    /// `true` when `user_id` is allowed to join `chat_id`.
    fn authorize(&self, chat_id: &str, user_id: &str) -> bool;
}

/// Non-blocking [`RoomAccess`] implementation for servers that enforce
/// membership and channel rules before sending [`SfuCommand::Join`].
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAllAccess;

impl RoomAccess for AllowAllAccess {
    fn authorize(&self, _chat_id: &str, _user_id: &str) -> bool {
        true
    }
}

/// Everything the SFU needs before it binds.
#[derive(Debug, Clone)]
pub struct SfuConfig {
    pub bind: SocketAddr,
    /// Address advertised in ICE candidates; defaults to the bound IP, or the
    /// detected egress IP when bound to a wildcard address.
    pub public_ip: Option<IpAddr>,
    pub max_participants: usize,
    /// Global limit of concurrent active rooms across the entire SFU.
    pub max_rooms: usize,
    /// Global limit of concurrent peers across all rooms.
    pub max_total_peers: usize,
}

impl SfuConfig {
    pub fn new(bind: SocketAddr) -> Self {
        Self {
            bind,
            public_ip: None,
            max_participants: SFU_MAX_PARTICIPANTS,
            max_rooms: SFU_MAX_ROOMS,
            max_total_peers: SFU_MAX_TOTAL_PEERS,
        }
    }
}

/// Which side of the SDP dance a text blob is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdpKind {
    Offer,
    Answer,
}

impl SdpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Offer => "offer",
            Self::Answer => "answer",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "offer" => Some(Self::Offer),
            "answer" => Some(Self::Answer),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Admission {
    Compatible,
    Protected(String), // fresh challenge of the joining device
    Guest(String),     // instance from validated JWT
}

impl Admission {
    fn allowed(&self, live: Option<(&str, bool)>) -> bool {
        match self {
            Self::Guest(id) => live == Some((id.as_str(), false)),
            Self::Protected(_) => live.is_none_or(|(_, encrypted)| encrypted),
            Self::Compatible => live.is_none_or(|(_, encrypted)| !encrypted),
        }
    }
}

/// Commands the server pushes into the SFU worker.
#[derive(Debug, Clone)]
pub enum SfuCommand {
    Join {
        admission: Admission,
        chat_id: String,
        session_id: String,
        user_id: String,
        device_id: String,
        display_name: String,
    },
    Sdp {
        chat_id: String,
        session_id: String,
        kind: SdpKind,
        sdp: String,
    },
    Ice {
        chat_id: String,
        session_id: String,
        candidate: String,
    },
    State {
        chat_id: String,
        session_id: String,
        muted: Option<bool>,
        camera_on: Option<bool>,
        screen_sharing: Option<bool>,
        audio_level: Option<f32>,
    },
    Leave {
        chat_id: String,
        session_id: String,
    },
    /// Immediately evict every device of `user_id` from `chat_id` (member
    /// kicked or left the chat).
    KickUser {
        chat_id: String,
        user_id: String,
    },
    /// Drop every peer of a WebSocket session (socket closed / session revoked).
    DisconnectSession {
        session_id: String,
    },
}

/// Events the SFU worker emits towards the server.
#[derive(Debug, Clone)]
pub enum SfuEvent {
    /// SDP offer or answer addressed to exactly one participant device.
    Sdp {
        chat_id: String,
        session_id: String,
        kind: SdpKind,
        sdp: String,
    },
    /// Trickle ICE candidate for one participant device.
    Ice {
        chat_id: String,
        session_id: String,
        candidate: String,
    },
    /// Full participant snapshot; `sessions` is the delivery list.
    Participants {
        chat_id: String,
        sessions: Vec<String>,
        participants: Vec<GroupCallParticipant>,
    },
    /// Only this device leaves; the room and other devices stay active.
    SessionEnded { chat_id: String, session_id: String },
    /// The room is gone; every listed session should stop the call UI.
    Ended {
        chat_id: String,
        sessions: Vec<String>,
    },
}

/// Last published state of one room. Read by `GET /api/chats/:id/call` without a
/// round trip to the worker thread.
#[derive(Debug, Clone, Default)]
pub struct RoomSnapshot {
    pub instance: String,
    pub protected: bool,
    pub challenges: Vec<String>,
    pub participants: Vec<GroupCallParticipant>,
    pub sessions: Vec<String>,
}

impl RoomSnapshot {
    pub fn is_active(&self) -> bool {
        !self.participants.is_empty()
    }
}

/// Bound SFU listener plus its command channel.
///
/// Cloning is cheap and shares the same worker; [`SfuHandle::spawn`] is
/// idempotent, the second caller is a no-op.
#[derive(Clone)]
pub struct SfuHandle {
    config: SfuConfig,
    local_addr: SocketAddr,
    candidate_ip: IpAddr,
    dtls_cert: (DtlsCert, Instant),
    socket: Arc<Mutex<Option<StdUdpSocket>>>,
    receiver: Arc<Mutex<Option<UnboundedReceiver<SfuCommand>>>>,
    commands: UnboundedSender<SfuCommand>,
    started: Arc<AtomicBool>,
    rooms: Arc<Mutex<HashMap<String, RoomSnapshot>>>,
    access: Arc<dyn RoomAccess>,
    outbound: tokio::sync::mpsc::Sender<SfuEvent>,
}

impl std::fmt::Debug for SfuHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SfuHandle")
            .field("local_addr", &self.local_addr)
            .field("candidate_ip", &self.candidate_ip)
            .field("max_participants", &self.config.max_participants)
            .finish_non_exhaustive()
    }
}

impl SfuHandle {
    pub fn guest_instance(&self, chat_id: &str) -> Option<String> {
        self.room(chat_id)
            .filter(|r| !r.protected)
            .map(|r| r.instance)
    }

    /// Bind the UDP socket and generate the ephemeral DTLS certificate. No
    /// thread is started yet.
    pub fn prepare(
        config: SfuConfig,
        access: Arc<dyn RoomAccess>,
        outbound: tokio::sync::mpsc::Sender<SfuEvent>,
    ) -> Result<Self, SfuError> {
        let socket = StdUdpSocket::bind(config.bind)?;
        socket.set_nonblocking(true)?;
        let local_addr = socket.local_addr()?;
        let candidate_ip = resolve_candidate_ip(&config, local_addr);
        let provider = str0m::crypto::from_feature_flags();
        let dtls_cert = provider
            .dtls_provider
            .generate_certificate()
            .ok_or(SfuError::NoCertificate)?;
        let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
        Ok(Self {
            config,
            local_addr,
            candidate_ip,
            dtls_cert: (dtls_cert, Instant::now()),
            socket: Arc::new(Mutex::new(Some(socket))),
            receiver: Arc::new(Mutex::new(Some(receiver))),
            commands,
            started: Arc::new(AtomicBool::new(false)),
            rooms: Arc::new(Mutex::new(HashMap::new())),
            access,
            outbound,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Address the ICE host candidate advertises.
    pub fn candidate_ip(&self) -> IpAddr {
        self.candidate_ip
    }

    pub fn max_participants(&self) -> usize {
        self.config.max_participants
    }

    /// Start the worker thread. Calling it twice is a no-op.
    pub fn spawn(&self) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(socket) = take(&self.socket) else {
            return;
        };
        let Some(receiver) = take(&self.receiver) else {
            return;
        };
        let worker = Worker {
            config: self.config.clone(),
            local_addr: self.local_addr,
            candidate_ip: self.candidate_ip,
            dtls_cert: self.dtls_cert.clone(),
            rooms: self.rooms.clone(),
            access: self.access.clone(),
            outbound: self.outbound.clone(),
        };
        let spawned = thread::Builder::new()
            .name("svyaz-sfu".to_string())
            .spawn(move || run_worker(worker, socket, receiver));
        if spawned.is_err() {
            warn!("[sfu] failed to start the worker thread");
        }
    }

    /// Queue a command. Returns `false` when the worker is already gone.
    pub fn send(&self, command: SfuCommand) -> bool {
        self.commands.send(command).is_ok()
    }

    /// Published participants of a room (empty when nobody is in the call).
    pub fn participants(&self, chat_id: &str) -> Vec<GroupCallParticipant> {
        self.rooms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(chat_id)
            .map(|room| room.participants.clone())
            .unwrap_or_default()
    }

    pub fn active_room_count(&self) -> usize {
        self.rooms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn room(&self, chat_id: &str) -> Option<RoomSnapshot> {
        self.rooms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(chat_id)
            .cloned()
    }

    /// Ask every participant device of `chat_id` to leave (chat deleted, call
    /// force-ended).
    pub fn leave_chat(&self, chat_id: &str) {
        let sessions = self
            .rooms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(chat_id)
            .map(|room| room.sessions.clone())
            .unwrap_or_default();
        for session_id in sessions {
            let _ = self.send(SfuCommand::Leave {
                chat_id: chat_id.to_string(),
                session_id,
            });
        }
    }

    /// Immediately remove every device of `user_id` from the call in `chat_id`.
    pub fn kick_user(&self, chat_id: &str, user_id: &str) {
        let _ = self.send(SfuCommand::KickUser {
            chat_id: chat_id.to_string(),
            user_id: user_id.to_string(),
        });
    }

    /// Drop every room membership of a WebSocket session.
    pub fn disconnect_session(&self, session_id: &str) {
        let _ = self.send(SfuCommand::DisconnectSession {
            session_id: session_id.to_string(),
        });
    }
}

fn take<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

fn resolve_candidate_ip(config: &SfuConfig, local: SocketAddr) -> IpAddr {
    if let Some(ip) = config.public_ip {
        return ip;
    }
    if !local.ip().is_unspecified() {
        return local.ip();
    }
    match detect_egress_ip() {
        Some(ip) => ip,
        None => {
            warn!("[sfu] no public IP configured and no egress route; using loopback");
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        }
    }
}

/// Best-effort local address of the default route. A connected UDP socket does
/// not send anything, the kernel only resolves the source address.
fn detect_egress_ip() -> Option<IpAddr> {
    let socket = StdUdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    socket.local_addr().ok().map(|addr| addr.ip())
}

// ---------------------------------------------------------------------------
// Worker thread
// ---------------------------------------------------------------------------

/// Worker state owned exclusively by the SFU worker thread.
struct Worker {
    config: SfuConfig,
    local_addr: SocketAddr,
    candidate_ip: IpAddr,
    dtls_cert: (DtlsCert, Instant),
    rooms: Arc<Mutex<HashMap<String, RoomSnapshot>>>,
    access: Arc<dyn RoomAccess>,
    outbound: tokio::sync::mpsc::Sender<SfuEvent>,
}

impl Worker {
    /// Return a fresh DTLS certificate, rotating it once it is at least 15 days
    /// old so long-lived processes never hand out an expired 30-day cert.
    fn current_dtls_cert(&mut self) -> DtlsCert {
        if self.dtls_cert.1.elapsed() >= DTLS_CERT_ROTATE_AFTER {
            let provider = str0m::crypto::from_feature_flags();
            match provider.dtls_provider.generate_certificate() {
                Some(cert) => {
                    info!("[sfu] rotated ephemeral DTLS certificate");
                    self.dtls_cert = (cert, Instant::now());
                }
                None => {
                    warn!("[sfu] failed to rotate DTLS certificate; keeping previous");
                }
            }
        }
        self.dtls_cert.0.clone()
    }
}

type PeerId = u64;

/// A negotiation message that must be sent to the browser.
type PeerSdp = (SdpKind, String);
/// A live video source `(peer, mid)` whose keyframe should be requested.
type LiveSource = (PeerId, Mid);
/// `(peer, mid, kind, slot)` of a live source, used to catch a joiner up.
type LiveTrack = (PeerId, Mid, MediaKind, SourceSlot);

/// Audio / camera / screen. The slot becomes the `track_id` of the forwarded
/// m-line so the receiving browser can label the tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceSlot {
    Audio,
    Camera,
    Screen,
}

impl SourceSlot {
    fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Camera => "camera",
            Self::Screen => "screen",
        }
    }

    fn for_track(kind: MediaKind, declared: Option<Self>, screen_sharing: bool) -> Self {
        match declared {
            Some(slot) => slot,
            None if kind.is_audio() => Self::Audio,
            None if screen_sharing => Self::Screen,
            None => Self::Camera,
        }
    }
}

struct TrackIn {
    mid: Mid,
    kind: MediaKind,
    slot: Option<SourceSlot>,
    live: bool,
    last_keyframe: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackOutState {
    ToOpen,
    Negotiating(Mid),
    /// Source left while the opening offer was still in flight; once the peer
    /// answers, transition to [`TrackOutState::ToStop`] and send `stop_media`.
    ToStopAfterOpen(Mid),
    Open(Mid),
    ToStop(Mid),
    NegotiatingStop(Mid),
}

struct TrackOut {
    source: PeerId,
    source_mid: Mid,
    kind: MediaKind,
    slot: SourceSlot,
    state: TrackOutState,
}

/// One browser device.
struct Peer {
    instance: String,
    challenge: Option<String>,
    id: PeerId,
    chat_id: String,
    session_id: String,
    user_id: String,
    device_id: String,
    display_name: String,
    rtc: Rtc,
    pending: Option<SdpPendingOffer>,
    tracks_in: Vec<TrackIn>,
    tracks_out: Vec<TrackOut>,
    muted: bool,
    camera_on: bool,
    screen_sharing: bool,
    audio_level: f32,
    joined_at: Instant,
    connected: bool,
}

impl Peer {
    #[allow(clippy::too_many_arguments)]
    fn new(
        worker: &mut Worker,
        id: PeerId,
        instance: String,
        challenge: Option<String>,
        chat_id: String,
        session_id: String,
        user_id: String,
        device_id: String,
        display_name: String,
    ) -> Result<Self, SfuError> {
        let cert = worker.current_dtls_cert();
        let mut builder = Rtc::builder();
        if challenge.is_some() {
            builder = builder
                .clear_codecs()
                .enable_opus(true, false)
                .enable_vp8(true);
        }
        let mut rtc = builder
            .set_ice_lite(true)
            .set_dtls_cert(cert)
            .build(Instant::now());
        let host = Candidate::host(
            SocketAddr::new(worker.candidate_ip, worker.local_addr.port()),
            Protocol::Udp,
        )
        .map_err(|err| SfuError::Candidate(err.to_string()))?;
        let _ = rtc.add_local_candidate(host);
        Ok(Self {
            id,
            instance,
            challenge,
            chat_id,
            session_id,
            user_id,
            device_id,
            display_name,
            rtc,
            pending: None,
            tracks_in: Vec::new(),
            tracks_out: Vec::new(),
            muted: false,
            camera_on: false,
            screen_sharing: false,
            audio_level: 0.0,
            joined_at: Instant::now(),
            connected: false,
        })
    }

    /// Create the initial `RecvOnly` m-lines and produce the first offer.
    fn start(&mut self) -> Option<PeerSdp> {
        let mut change = self.rtc.sdp_api();
        let audio = change.add_media(
            MediaKind::Audio,
            Direction::RecvOnly,
            Some("svyaz".to_string()),
            Some("audio".to_string()),
            None,
        );
        let camera = change.add_media(
            MediaKind::Video,
            Direction::RecvOnly,
            Some("svyaz".to_string()),
            Some("camera".to_string()),
            None,
        );
        let screen = change.add_media(
            MediaKind::Video,
            Direction::RecvOnly,
            Some("svyaz".to_string()),
            Some("screen".to_string()),
            None,
        );
        let (offer, pending) = change.apply()?;
        self.pending = Some(pending);
        self.push_receive_track(audio, MediaKind::Audio, SourceSlot::Audio);
        self.push_receive_track(camera, MediaKind::Video, SourceSlot::Camera);
        self.push_receive_track(screen, MediaKind::Video, SourceSlot::Screen);
        Some((SdpKind::Offer, offer.to_sdp_string()))
    }

    fn push_receive_track(&mut self, mid: Mid, kind: MediaKind, slot: SourceSlot) {
        if self.tracks_in.iter().any(|track| track.mid == mid) {
            return;
        }
        self.tracks_in.push(TrackIn {
            mid,
            kind,
            slot: Some(slot),
            live: false,
            last_keyframe: None,
        });
    }

    fn participant(&self) -> GroupCallParticipant {
        GroupCallParticipant {
            peer_id: self.id,
            user_id: self.user_id.clone(),
            device_id: self.device_id.clone(),
            display_name: self.display_name.clone(),
            muted: self.muted,
            camera_on: self.camera_on,
            screen_sharing: self.screen_sharing,
            audio_level: self.audio_level.clamp(0.0, 1.0),
        }
    }

    fn sdp_event(&self, kind: SdpKind, sdp: String) -> SfuEvent {
        SfuEvent::Sdp {
            chat_id: self.chat_id.clone(),
            session_id: self.session_id.clone(),
            kind,
            sdp,
        }
    }

    /// Live tracks of this peer, used to catch a fresh joiner up.
    fn live_tracks(&self) -> Vec<LiveTrack> {
        self.tracks_in
            .iter()
            .filter(|track| track.live)
            .map(|track| {
                (
                    self.id,
                    track.mid,
                    track.kind,
                    SourceSlot::for_track(track.kind, track.slot, self.screen_sharing),
                )
            })
            .collect()
    }

    /// Ensure a `SendOnly` m-line exists for `source`/`mid`.
    fn ensure_forward(&mut self, source: PeerId, mid: Mid, kind: MediaKind, slot: SourceSlot) {
        if self
            .tracks_out
            .iter()
            .any(|track| track.source == source && track.source_mid == mid)
        {
            return;
        }
        self.tracks_out.push(TrackOut {
            source,
            source_mid: mid,
            kind,
            slot,
            state: TrackOutState::ToOpen,
        });
    }

    /// Reconcile the local picture with an offer. Returns `false` when nothing
    /// had to change (or a negotiation is already pending).
    fn negotiate_if_needed(&mut self) -> Option<PeerSdp> {
        if self.pending.is_some() {
            return None;
        }
        let mut change = self.rtc.sdp_api();
        for track in &mut self.tracks_out {
            match track.state {
                TrackOutState::ToOpen => {
                    let mid = change.add_media(
                        track.kind,
                        Direction::SendOnly,
                        Some(format!("svyaz-{}", track.source)),
                        Some(track.slot.as_str().to_string()),
                        None,
                    );
                    track.state = TrackOutState::Negotiating(mid);
                }
                TrackOutState::ToStop(mid) => {
                    change.stop_media(mid);
                    track.state = TrackOutState::NegotiatingStop(mid);
                }
                _ => {}
            }
        }
        if !change.has_changes() {
            return None;
        }
        let (offer, pending) = change.apply()?;
        self.pending = Some(pending);
        Some((SdpKind::Offer, offer.to_sdp_string()))
    }

    /// Handle the browser's answer to our latest offer.
    fn accept_answer(&mut self, sdp: &str) -> (Option<PeerSdp>, Vec<LiveSource>) {
        let answer = match SdpAnswer::from_sdp_string(sdp) {
            Ok(answer) => answer,
            Err(err) => {
                warn!("[sfu] bad answer from {}: {err}", self.session_id);
                return (None, Vec::new());
            }
        };
        let Some(pending) = self.pending.take() else {
            warn!("[sfu] unsolicited answer from {}", self.session_id);
            return (None, Vec::new());
        };
        if let Err(err) = self.rtc.sdp_api().accept_answer(pending, answer) {
            warn!("[sfu] answer rejected for {}: {err:?}", self.session_id);
            self.rtc.disconnect();
            return (None, Vec::new());
        }
        let mut opened = Vec::new();
        for track in &mut self.tracks_out {
            match track.state {
                TrackOutState::Negotiating(mid) => {
                    track.state = TrackOutState::Open(mid);
                    if track.kind.is_video() {
                        opened.push((track.source, track.source_mid));
                    }
                }
                TrackOutState::ToStopAfterOpen(mid) => {
                    track.state = TrackOutState::ToStop(mid);
                }
                _ => {}
            }
        }
        self.tracks_out
            .retain(|track| !matches!(track.state, TrackOutState::NegotiatingStop(_)));
        // More sources might have gone live (or left while negotiating) while
        // the offer was in flight. The follow-up offer must be sent by the
        // caller: keeping it here would leave `pending` set forever.
        let follow_up = self.negotiate_if_needed();
        (follow_up, opened)
    }

    /// Fallback: the browser renegotiated with its own offer. Everything it adds
    /// is treated as a receive track.
    fn accept_offer(&mut self, sdp: &str) -> Option<PeerSdp> {
        let offer = match SdpOffer::from_sdp_string(sdp) {
            Ok(offer) => offer,
            Err(err) => {
                warn!("[sfu] bad offer from {}: {err}", self.session_id);
                return None;
            }
        };
        let answer = match self.rtc.sdp_api().accept_offer(offer) {
            Ok(answer) => answer,
            Err(err) => {
                warn!("[sfu] offer rejected from {}: {err:?}", self.session_id);
                self.rtc.disconnect();
                return None;
            }
        };
        // `accept_offer` invalidates any pending local offer.
        self.pending = None;
        self.tracks_out.retain_mut(|track| match track.state {
            TrackOutState::Negotiating(_) => {
                track.state = TrackOutState::ToOpen;
                true
            }
            TrackOutState::ToStopAfterOpen(_) => false,
            TrackOutState::NegotiatingStop(mid) => {
                track.state = TrackOutState::ToStop(mid);
                true
            }
            _ => true,
        });
        Some((SdpKind::Answer, answer.to_sdp_string()))
    }

    fn handle_event(&mut self, event: Event, queue: &mut VecDeque<Propagated>) {
        match event {
            Event::IceConnectionStateChange(state) => match state {
                IceConnectionState::Connected | IceConnectionState::Completed => {
                    self.connected = true;
                }
                IceConnectionState::Disconnected => {
                    self.rtc.disconnect();
                }
                _ => {}
            },
            Event::MediaAdded(added) => {
                if !self.tracks_in.iter().any(|track| track.mid == added.mid) {
                    self.tracks_in.push(TrackIn {
                        mid: added.mid,
                        kind: added.kind,
                        slot: None,
                        live: false,
                        last_keyframe: None,
                    });
                }
            }
            Event::MediaData(data) => {
                let mut became_live = None;
                if let Some(track) = self.tracks_in.iter_mut().find(|t| t.mid == data.mid) {
                    if !track.live {
                        track.live = true;
                        became_live = Some(SourceSlot::for_track(
                            track.kind,
                            track.slot,
                            self.screen_sharing,
                        ));
                    }
                }
                if let Some(slot) = became_live {
                    queue.push_back(Propagated::TrackLive {
                        peer: self.id,
                        mid: data.mid,
                        slot,
                    });
                }
                if !data.contiguous {
                    self.request_keyframe_throttled(data.mid, data.rid, KeyframeRequestKind::Fir);
                }
                queue.push_back(Propagated::MediaData {
                    peer: self.id,
                    data: Box::new(data),
                });
            }
            Event::KeyframeRequest(request) => {
                if let Some(track) = self.tracks_out.iter().find(
                    |track| matches!(track.state, TrackOutState::Open(mid) if mid == request.mid),
                ) {
                    queue.push_back(Propagated::KeyframeToSource {
                        source: track.source,
                        mid: track.source_mid,
                        rid: request.rid,
                        kind: request.kind,
                    });
                }
            }
            _ => {}
        }
    }

    /// Forward one depayloaded frame to the `SendOnly` m-line of this peer.
    fn forward(&mut self, source: PeerId, data: &MediaData) {
        let Some(mid) = self
            .tracks_out
            .iter()
            .find(|track| track.source == source && track.source_mid == data.mid)
            .and_then(|track| match track.state {
                TrackOutState::Open(mid) => Some(mid),
                _ => None,
            })
        else {
            return;
        };
        let Some(writer) = self.rtc.writer(mid) else {
            return;
        };
        let Some(pt) = writer.match_params(data.params) else {
            return;
        };
        if let Err(err) = writer.write(pt, data.network_time, data.time, data.data.clone()) {
            warn!(
                "[sfu] write for {} failed (dropping frame): {err:?}",
                self.session_id
            );
        }
    }

    fn request_keyframe_throttled(
        &mut self,
        mid: Mid,
        rid: Option<Rid>,
        kind: KeyframeRequestKind,
    ) {
        let Some(track) = self.tracks_in.iter_mut().find(|track| track.mid == mid) else {
            return;
        };
        if track
            .last_keyframe
            .is_some_and(|at| at.elapsed() < KEYFRAME_INTERVAL)
        {
            return;
        }
        let Some(mut writer) = self.rtc.writer(mid) else {
            return;
        };
        let _ = writer.request_keyframe(rid, kind);
        track.last_keyframe = Some(Instant::now());
    }

    fn request_keyframe_from_source(
        &mut self,
        mid: Mid,
        rid: Option<Rid>,
        kind: KeyframeRequestKind,
    ) {
        let Some(mut writer) = self.rtc.writer(mid) else {
            return;
        };
        let _ = writer.request_keyframe(rid, kind);
    }
}

/// Media and control flow between peers of the same room.
enum Propagated {
    TrackLive {
        peer: PeerId,
        mid: Mid,
        slot: SourceSlot,
    },
    MediaData {
        peer: PeerId,
        data: Box<MediaData>,
    },
    KeyframeToSource {
        source: PeerId,
        mid: Mid,
        rid: Option<Rid>,
        kind: KeyframeRequestKind,
    },
}

fn run_worker(worker: Worker, std_socket: StdUdpSocket, receiver: UnboundedReceiver<SfuCommand>) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            warn!("[sfu] failed to build tokio runtime: {err}");
            return;
        }
    };
    runtime.block_on(run_async(worker, std_socket, receiver));
}

async fn run_async(
    mut worker: Worker,
    std_socket: StdUdpSocket,
    mut receiver: UnboundedReceiver<SfuCommand>,
) {
    let socket = match UdpSocket::from_std(std_socket) {
        Ok(s) => s,
        Err(err) => {
            warn!("[sfu] failed to wrap UDP socket: {err}");
            return;
        }
    };
    let bound = socket.local_addr().unwrap_or(worker.local_addr);
    info!(
        "[sfu] worker started on udp://{bound} (candidate {})",
        worker.candidate_ip
    );

    let mut peers: Vec<Peer> = Vec::new();
    let mut next_id: PeerId = 1;
    let mut queue: VecDeque<Propagated> = VecDeque::new();
    let mut dirty: HashSet<String> = HashSet::new();
    let mut buf = vec![0u8; MAX_DATAGRAM];

    loop {
        // 1. Commands from the server.
        loop {
            match receiver.try_recv() {
                Ok(command) => handle_command(
                    &mut worker,
                    &mut peers,
                    &mut next_id,
                    command,
                    &mut dirty,
                    &mut queue,
                ),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    info!("[sfu] command channel closed, stopping worker");
                    return;
                }
            }
        }

        // 2. Drop sockets that died or never connected.
        sweep(&mut peers, &mut dirty);

        // 3. Poll every peer until it asks for a wakeup.
        let mut deadline = Instant::now() + ACTIVE_POLL_CAP;
        for peer in &mut peers {
            let at = poll_peer(&worker, peer, &socket, &mut queue).await;
            deadline = deadline.min(at);
        }

        // 4. Drain propagated peer-to-peer items before re-polling peers.
        if !queue.is_empty() {
            while let Some(item) = queue.pop_front() {
                propagate(&mut peers, item, &mut dirty);
            }
            continue;
        }

        // 5. Publish changed rooms immediately before waiting.
        for chat_id in dirty.drain() {
            publish(&worker, &peers, &chat_id);
        }

        // 6. Wait for the next command, incoming UDP datagram, or str0m timer.
        if peers.is_empty() {
            tokio::select! {
                biased;
                cmd = receiver.recv() => {
                    match cmd {
                        Some(command) => handle_command(
                            &mut worker,
                            &mut peers,
                            &mut next_id,
                            command,
                            &mut dirty,
                            &mut queue,
                        ),
                        None => {
                            info!("[sfu] command channel closed, stopping worker");
                            return;
                        }
                    }
                }
                ready = socket.readable() => {
                    if ready.is_ok() {
                        // Discard stray datagrams while no peers exist so the
                        // kernel receive queue stays clean.
                        for _ in 0..MAX_DATAGRAMS_PER_TURN {
                            buf.resize(MAX_DATAGRAM, 0);
                            match socket.try_recv_from(&mut buf) {
                                Ok(_) => {}
                                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                                Err(_) => break,
                            }
                        }
                    }
                }
            }
            continue;
        }

        let wake_at = deadline.max(Instant::now() + Duration::from_millis(1));
        let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(wake_at));
        tokio::pin!(sleep);
        tokio::select! {
            biased;
            cmd = receiver.recv() => {
                match cmd {
                    Some(command) => handle_command(
                        &mut worker,
                        &mut peers,
                        &mut next_id,
                        command,
                        &mut dirty,
                        &mut queue,
                    ),
                    None => {
                        info!("[sfu] command channel closed, stopping worker");
                        return;
                    }
                }
            }
            ready = socket.readable() => {
                if ready.is_ok() {
                    for _ in 0..MAX_DATAGRAMS_PER_TURN {
                        match read_datagram(&socket, &mut buf, bound) {
                            DatagramRead::Packet(input) => {
                                if let Some(peer) =
                                    peers.iter_mut().find(|peer| peer.rtc.accepts(&input))
                                {
                                    if let Err(err) = peer.rtc.handle_input(input) {
                                        debug!(
                                            "[sfu] peer {} input error: {err:?}",
                                            peer.session_id
                                        );
                                        peer.rtc.disconnect();
                                    }
                                }
                            }
                            DatagramRead::WouldBlock => break,
                            DatagramRead::Transient => continue,
                        }
                    }
                }
            }
            _ = &mut sleep => {}
        }

        // 7. Drive timers.
        let now = Instant::now();
        for peer in &mut peers {
            if peer.rtc.is_alive() {
                let _ = peer.rtc.handle_input(Input::Timeout(now));
            }
        }
    }
}

async fn poll_peer(
    worker: &Worker,
    peer: &mut Peer,
    socket: &UdpSocket,
    queue: &mut VecDeque<Propagated>,
) -> Instant {
    loop {
        if !peer.rtc.is_alive() {
            return Instant::now();
        }
        if let Some((kind, sdp)) = peer.negotiate_if_needed() {
            // Never block the media thread on signalling.
            let _ = worker.outbound.try_send(peer.sdp_event(kind, sdp));
        }
        match peer.rtc.poll_output() {
            Ok(Output::Transmit(transmit)) => {
                if let Err(err) = socket
                    .send_to(&transmit.contents, transmit.destination)
                    .await
                {
                    debug!("[sfu] send to {} failed: {err}", transmit.destination);
                }
            }
            Ok(Output::Timeout(at)) => return at,
            Ok(Output::Event(event)) => peer.handle_event(event, queue),
            Err(err) => {
                warn!("[sfu] poll_output for {} failed: {err:?}", peer.session_id);
                peer.rtc.disconnect();
                return Instant::now();
            }
        }
    }
}

// `Input` embeds a fixed-size datagram buffer; boxing it would allocate once
// per received packet on the media hot path, so the variant stays inline.
#[allow(clippy::large_enum_variant)]
enum DatagramRead<'a> {
    Packet(Input<'a>),
    WouldBlock,
    Transient,
}

fn read_datagram<'a>(
    socket: &UdpSocket,
    buf: &'a mut Vec<u8>,
    local: SocketAddr,
) -> DatagramRead<'a> {
    buf.resize(MAX_DATAGRAM, 0);
    match socket.try_recv_from(buf) {
        Ok((len, source)) => {
            buf.truncate(len);
            let Ok(contents) = buf.as_slice().try_into() else {
                return DatagramRead::Transient;
            };
            DatagramRead::Packet(Input::Receive(
                Instant::now(),
                str0m::net::Receive {
                    proto: Protocol::Udp,
                    source,
                    destination: local,
                    contents,
                },
            ))
        }
        Err(err) => match err.kind() {
            ErrorKind::WouldBlock | ErrorKind::TimedOut => DatagramRead::WouldBlock,
            ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused => DatagramRead::Transient,
            _ => {
                debug!("[sfu] recv_from failed: {err}");
                DatagramRead::WouldBlock
            }
        },
    }
}

fn propagate(peers: &mut [Peer], item: Propagated, dirty: &mut HashSet<String>) {
    match item {
        Propagated::TrackLive { peer, mid, slot } => {
            let Some(origin) = peers.iter().find(|candidate| candidate.id == peer) else {
                return;
            };
            let chat_id = origin.chat_id.clone();
            let kind = origin
                .tracks_in
                .iter()
                .find(|track| track.mid == mid)
                .map(|track| track.kind)
                .unwrap_or(MediaKind::Video);
            dirty.insert(chat_id.clone());
            for other in peers
                .iter_mut()
                .filter(|other| other.chat_id == chat_id && other.id != peer)
            {
                other.ensure_forward(peer, mid, kind, slot);
            }
        }
        Propagated::MediaData { peer, data } => {
            let Some(chat_id) = peers
                .iter()
                .find(|candidate| candidate.id == peer)
                .map(|candidate| candidate.chat_id.clone())
            else {
                return;
            };
            for other in peers
                .iter_mut()
                .filter(|other| other.chat_id == chat_id && other.id != peer)
            {
                other.forward(peer, &data);
            }
        }
        Propagated::KeyframeToSource {
            source,
            mid,
            rid,
            kind,
        } => {
            if let Some(origin) = peers.iter_mut().find(|candidate| candidate.id == source) {
                origin.request_keyframe_from_source(mid, rid, kind);
            }
        }
    }
}

fn sweep(peers: &mut Vec<Peer>, dirty: &mut HashSet<String>) {
    let dead: Vec<PeerId> = peers
        .iter()
        .filter(|peer| {
            !peer.rtc.is_alive() || (!peer.connected && peer.joined_at.elapsed() > JOIN_TIMEOUT)
        })
        .map(|peer| peer.id)
        .collect();
    for id in dead {
        if let Some(peer) = remove_peer(peers, id) {
            dirty.insert(peer.chat_id);
        }
    }
}

/// Remove a peer and stop every forward that was sourced from it.
fn remove_peer(peers: &mut Vec<Peer>, id: PeerId) -> Option<Peer> {
    let index = peers.iter().position(|peer| peer.id == id)?;
    let peer = peers.remove(index);
    let chat_id = peer.chat_id.clone();
    for other in peers.iter_mut().filter(|other| other.chat_id == chat_id) {
        other.tracks_out.retain_mut(|track| {
            if track.source != id {
                return true;
            }
            match track.state {
                TrackOutState::Open(mid) => {
                    track.state = TrackOutState::ToStop(mid);
                    true
                }
                TrackOutState::Negotiating(mid) => {
                    track.state = TrackOutState::ToStopAfterOpen(mid);
                    true
                }
                TrackOutState::ToOpen => false,
                TrackOutState::ToStopAfterOpen(_)
                | TrackOutState::ToStop(_)
                | TrackOutState::NegotiatingStop(_) => true,
            }
        });
    }
    Some(peer)
}

fn handle_command(
    worker: &mut Worker,
    peers: &mut Vec<Peer>,
    next_id: &mut PeerId,
    command: SfuCommand,
    dirty: &mut HashSet<String>,
    queue: &mut VecDeque<Propagated>,
) {
    match command {
        SfuCommand::Join {
            admission,
            chat_id,
            session_id,
            user_id,
            device_id,
            display_name,
        } => {
            let live = peers.iter().find(|p| p.chat_id == chat_id);
            if !admission.allowed(live.map(|p| (p.instance.as_str(), p.challenge.is_some())))
                || (matches!(admission, Admission::Protected(_))
                    && peers
                        .iter()
                        .any(|p| p.chat_id == chat_id && p.device_id == device_id))
                || !worker.access.authorize(&chat_id, &user_id)
            {
                warn!("[sfu] join rejected for {user_id} in {chat_id}");
                let _ = worker.outbound.try_send(SfuEvent::SessionEnded {
                    chat_id,
                    session_id,
                });
                return;
            }
            let instance = live
                .map(|p| p.instance.clone())
                .unwrap_or_else(|| hex::encode(rand::random::<[u8; 16]>()));
            let challenge = match admission {
                Admission::Protected(nonce) => Some(nonce),
                _ => None,
            };
            // A rejoin of the same socket replaces the old peer.
            if let Some(existing) = peers
                .iter()
                .position(|peer| peer.chat_id == chat_id && peer.session_id == session_id)
            {
                let id = peers[existing].id;
                remove_peer(peers, id);
            }
            if peers.iter().filter(|peer| peer.chat_id == chat_id).count()
                >= worker.config.max_participants
            {
                warn!("[sfu] room {chat_id} is full");
                let _ = worker.outbound.try_send(SfuEvent::SessionEnded {
                    chat_id,
                    session_id,
                });
                return;
            }
            if peers.len() >= worker.config.max_total_peers {
                warn!(
                    "[sfu] global peer limit ({}) reached",
                    worker.config.max_total_peers
                );
                let _ = worker.outbound.try_send(SfuEvent::SessionEnded {
                    chat_id,
                    session_id,
                });
                return;
            }
            let room_exists = peers.iter().any(|peer| peer.chat_id == chat_id);
            if !room_exists {
                let active_rooms: HashSet<&str> =
                    peers.iter().map(|peer| peer.chat_id.as_str()).collect();
                if active_rooms.len() >= worker.config.max_rooms {
                    warn!(
                        "[sfu] global room limit ({}) reached",
                        worker.config.max_rooms
                    );
                    let _ = worker.outbound.try_send(SfuEvent::SessionEnded {
                        chat_id,
                        session_id,
                    });
                    return;
                }
            }

            let id = *next_id;
            *next_id += 1;
            let mut peer = match Peer::new(
                worker,
                id,
                instance,
                challenge,
                chat_id.clone(),
                session_id,
                user_id,
                device_id,
                display_name,
            ) {
                Ok(peer) => peer,
                Err(err) => {
                    warn!("[sfu] cannot create peer: {err}");
                    return;
                }
            };

            // Catch the newcomer up on sources that are already flowing.
            let existing: Vec<LiveTrack> = peers
                .iter()
                .filter(|p| p.chat_id == chat_id)
                .flat_map(|p| p.live_tracks())
                .collect();
            for (source, mid, kind, slot) in existing {
                peer.ensure_forward(source, mid, kind, slot);
            }

            if let Some((kind, sdp)) = peer.start() {
                let _ = worker.outbound.try_send(peer.sdp_event(kind, sdp));
            }
            peers.push(peer);
            dirty.insert(chat_id);
        }
        SfuCommand::Sdp {
            chat_id,
            session_id,
            kind,
            sdp,
        } => {
            let Some(peer) = peers
                .iter_mut()
                .find(|peer| peer.chat_id == chat_id && peer.session_id == session_id)
            else {
                return;
            };
            match kind {
                SdpKind::Offer => {
                    if let Some((kind, sdp)) = peer.accept_offer(&sdp) {
                        let _ = worker.outbound.try_send(peer.sdp_event(kind, sdp));
                    }
                }
                SdpKind::Answer => {
                    let (offer, opened) = peer.accept_answer(&sdp);
                    for (source, mid) in opened {
                        queue.push_back(Propagated::KeyframeToSource {
                            source,
                            mid,
                            rid: None,
                            kind: KeyframeRequestKind::Pli,
                        });
                    }
                    if let Some((kind, sdp)) = offer {
                        let _ = worker.outbound.try_send(peer.sdp_event(kind, sdp));
                    }
                }
            }
            dirty.insert(chat_id);
        }
        SfuCommand::Ice {
            chat_id,
            session_id,
            candidate,
        } => {
            let Some(peer) = peers
                .iter_mut()
                .find(|peer| peer.chat_id == chat_id && peer.session_id == session_id)
            else {
                return;
            };
            let trimmed = candidate.trim();
            let value = trimmed.strip_prefix("a=").unwrap_or(trimmed);
            let value = value.strip_prefix("candidate:").unwrap_or(value);
            match Candidate::from_sdp_string(value) {
                Ok(candidate) => peer.rtc.add_remote_candidate(candidate),
                Err(err) => debug!("[sfu] ignoring malformed ICE candidate: {err}"),
            }
        }
        SfuCommand::State {
            chat_id,
            session_id,
            muted,
            camera_on,
            screen_sharing,
            audio_level,
        } => {
            let Some(peer) = peers
                .iter_mut()
                .find(|peer| peer.chat_id == chat_id && peer.session_id == session_id)
            else {
                return;
            };
            if let Some(value) = muted {
                peer.muted = value;
            }
            if let Some(value) = camera_on {
                peer.camera_on = value;
            }
            if let Some(value) = screen_sharing {
                peer.screen_sharing = value;
            }
            if let Some(value) = audio_level {
                if peer.challenge.is_none() {
                    peer.audio_level = value.clamp(0.0, 1.0);
                }
            }
            dirty.insert(chat_id);
        }
        SfuCommand::Leave {
            chat_id,
            session_id,
        } => {
            if let Some(peer) = peers
                .iter()
                .find(|peer| peer.chat_id == chat_id && peer.session_id == session_id)
            {
                let id = peer.id;
                remove_peer(peers, id);
                dirty.insert(chat_id);
            }
        }
        SfuCommand::KickUser { chat_id, user_id } => {
            let ids: Vec<PeerId> = peers
                .iter()
                .filter(|peer| peer.chat_id == chat_id && peer.user_id == user_id)
                .map(|peer| peer.id)
                .collect();
            if ids.is_empty() {
                return;
            }
            let mut kicked_sessions = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(peer) = remove_peer(peers, id) {
                    kicked_sessions.push(peer.session_id);
                }
            }
            dirty.insert(chat_id.clone());
            // When other participants remain in the room, `publish` only sends
            // a snapshot to them — explicitly notify the kicked user's devices
            // so their call UI tears down immediately.
            let room_has_others = peers.iter().any(|peer| peer.chat_id == chat_id);
            if room_has_others && !kicked_sessions.is_empty() {
                for session_id in kicked_sessions {
                    let _ = worker.outbound.try_send(SfuEvent::SessionEnded {
                        chat_id: chat_id.clone(),
                        session_id,
                    });
                }
            }
        }
        SfuCommand::DisconnectSession { session_id } => {
            let ids: Vec<PeerId> = peers
                .iter()
                .filter(|peer| peer.session_id == session_id)
                .map(|peer| peer.id)
                .collect();
            for id in ids {
                if let Some(peer) = remove_peer(peers, id) {
                    dirty.insert(peer.chat_id);
                }
            }
        }
    }
}

/// Recompute the participant snapshot of one room and notify every session.
fn publish(worker: &Worker, peers: &[Peer], chat_id: &str) {
    let members: Vec<&Peer> = peers
        .iter()
        .filter(|peer| peer.chat_id == chat_id)
        .collect();
    let participants: Vec<GroupCallParticipant> =
        members.iter().map(|peer| peer.participant()).collect();
    let sessions: Vec<String> = members.iter().map(|peer| peer.session_id.clone()).collect();

    let previous = {
        let mut rooms = worker
            .rooms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if members.is_empty() {
            rooms.remove(chat_id)
        } else {
            rooms.insert(
                chat_id.to_string(),
                RoomSnapshot {
                    instance: members[0].instance.clone(),
                    protected: members[0].challenge.is_some(),
                    challenges: members.iter().filter_map(|p| p.challenge.clone()).collect(),
                    participants: participants.clone(),
                    sessions: sessions.clone(),
                },
            )
        }
    };

    if members.is_empty() {
        if let Some(previous) = previous {
            let _ = worker.outbound.try_send(SfuEvent::Ended {
                chat_id: chat_id.to_string(),
                sessions: previous.sessions,
            });
        }
        return;
    }

    let _ = worker.outbound.try_send(SfuEvent::Participants {
        chat_id: chat_id.to_string(),
        sessions,
        participants,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_is_bound_to_the_live_instance() {
        let guest = Admission::Guest("first".into());
        assert!(!guest.allowed(None));
        assert!(guest.allowed(Some(("first", false))));
        assert!(!guest.allowed(Some(("second", false))));
        assert!(!guest.allowed(Some(("first", true))));
        assert!(!Admission::Compatible.allowed(Some(("first", true))));
        assert!(!Admission::Protected("nonce".into()).allowed(Some(("first", false))));
    }

    #[test]
    fn sdp_kind_round_trips_and_rejects_junk() {
        assert_eq!(SdpKind::parse("offer"), Some(SdpKind::Offer));
        assert_eq!(SdpKind::parse(" ANSWER "), Some(SdpKind::Answer));
        assert_eq!(SdpKind::parse("answerer"), None);
        assert_eq!(SdpKind::Offer.as_str(), "offer");
        assert_eq!(SdpKind::Answer.as_str(), "answer");
    }

    #[test]
    fn slot_follows_the_declared_track_or_the_screen_flag() {
        assert_eq!(
            SourceSlot::for_track(MediaKind::Audio, None, true),
            SourceSlot::Audio
        );
        assert_eq!(
            SourceSlot::for_track(MediaKind::Video, None, true),
            SourceSlot::Screen
        );
        assert_eq!(
            SourceSlot::for_track(MediaKind::Video, None, false),
            SourceSlot::Camera
        );
        assert_eq!(
            SourceSlot::for_track(MediaKind::Video, Some(SourceSlot::Screen), false),
            SourceSlot::Screen
        );
    }

    #[test]
    fn explicit_public_ip_wins_over_the_bound_address() {
        let mut config = SfuConfig::new("0.0.0.0:0".parse().unwrap());
        config.public_ip = Some("203.0.113.7".parse().unwrap());
        let local: SocketAddr = "0.0.0.0:40000".parse().unwrap();
        assert_eq!(
            resolve_candidate_ip(&config, local),
            "203.0.113.7".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn a_concrete_bind_address_is_used_as_candidate() {
        let config = SfuConfig::new("127.0.0.1:0".parse().unwrap());
        let local: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        assert_eq!(
            resolve_candidate_ip(&config, local),
            "127.0.0.1".parse::<IpAddr>().unwrap()
        );
    }
}
