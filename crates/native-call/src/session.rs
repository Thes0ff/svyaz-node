//! `str0m`-backed call session: ICE/DTLS/SRTP plus the Opus media plane.
//!
//! One [`NativeCallSession`] owns a worker thread that drives a real
//! [`str0m::Rtc`] over a non-blocking UDP socket. The session covers the three
//! shapes the product needs:
//!
//! * [`CallMode::PeerOfferer`] / [`CallMode::PeerAnswerer`] — a 1-on-1 call with
//!   an audio m-line offered by the caller;
//! * [`CallMode::SfuParticipant`] — a group call: the SFU offers the m-lines
//!   (and renegotiates when participants join), the client answers.
//!
//! Only local `host` candidates and an optional `srflx` candidate obtained from
//! a `stun:` server are gathered. TURN relaying is *not* driven here yet: the
//! data path is added together with the Tauri wiring.
//!
//! Video support is scaffolded for stage 2 ([`VideoSender`]): an encoded frame
//! is handed to the worker through a bounded channel and written on the
//! negotiated video m-line, or dropped when no such m-line exists.
//!
//! Everything the UI needs is emitted as [`NativeCallEvent`]; all state changes
//! are made on the worker thread, so the public API is lock-light and `Sync`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use messeger_audio_engine::{AudioEngine, AudioLevel, PlaybackBuffer};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::format::Codec;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use crate::jitter::CALL_FRAME_SAMPLES;
use crate::mixer::{Mixer, TrackKey};
use crate::turn::{resolve_server_url, stun_binding, IceServerConfig};

/// Wall-clock slice of one worker iteration.
const TICK: Duration = Duration::from_millis(4);
/// One mixer frame is 20 ms of 48 kHz mono audio.
const MIX_PERIOD: Duration = Duration::from_millis(20);
/// How often the remote audio level is reported to the UI.
const LEVEL_PERIOD: Duration = Duration::from_millis(200);
/// If the mixer falls further behind than this (a scheduler stall or a
/// debugger pause), resynchronise instead of emitting a burst of frames.
const MAX_MIX_LAG: Duration = Duration::from_millis(100);
const AUDIO_QUEUE: usize = 64;
const VIDEO_QUEUE: usize = 32;

/// Which side of the signalling this session plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallMode {
    /// 1-on-1 caller: offers an audio m-line.
    PeerOfferer,
    /// 1-on-1 callee: accepts the offer and answers.
    PeerAnswerer,
    /// Group call: answers server-initiated offers, including renegotiation.
    SfuParticipant,
}

/// Kind of a local SDP that is being emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdpKind {
    Offer,
    Answer,
}

/// ICE state as reported to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeIceState {
    New,
    Checking,
    Connected,
    Completed,
    Disconnected,
    Closed,
}

impl NativeIceState {
    fn as_u8(self) -> u8 {
        match self {
            Self::New => 0,
            Self::Checking => 1,
            Self::Connected => 2,
            Self::Completed => 3,
            Self::Disconnected => 4,
            Self::Closed => 5,
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Checking,
            2 => Self::Connected,
            3 => Self::Completed,
            4 => Self::Disconnected,
            5 => Self::Closed,
            _ => Self::New,
        }
    }
}

/// Everything the session needs before it can start.
#[derive(Debug, Clone)]
pub struct NativeCallConfig {
    pub mode: CallMode,
    /// `stun:` entries are used for `srflx`; `turn:` entries are accepted but
    /// not relayed on this step.
    pub ice_servers: Vec<IceServerConfig>,
    /// UDP bind address; `0.0.0.0:0` when unset.
    pub bind_addr: Option<SocketAddr>,
    /// Advertise loopback `host` candidates (tests and local-only calls).
    pub include_loopback: bool,
}

impl NativeCallConfig {
    pub fn new(mode: CallMode) -> Self {
        Self {
            mode,
            ice_servers: Vec::new(),
            bind_addr: None,
            include_loopback: false,
        }
    }

    /// Loopback-only setup used by the integration tests and by local calls.
    pub fn loopback(mode: CallMode) -> Self {
        Self {
            bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            include_loopback: true,
            ..Self::new(mode)
        }
    }
}

/// Event stream consumed by the shell (Tauri commands on step 3Б-2).
#[derive(Debug, Clone)]
pub enum NativeCallEvent {
    /// New local SDP to relay to the remote side.
    LocalSdp { kind: SdpKind, sdp: String },
    /// A local ICE candidate for trickle ICE (`a=candidate:...`).
    LocalIce { candidate: String },
    /// ICE progressed.
    IceState(NativeIceState),
    /// Level of the *remote* audio rendered into the playback buffer.
    AudioLevel(AudioLevel),
    /// Non-fatal problem worth surfacing to the user.
    Error(String),
}

/// Errors returned by the session API.
#[derive(Debug, thiserror::Error)]
pub enum NativeCallError {
    #[error("the call session has stopped")]
    Stopped,
    #[error("audio engine failed: {0}")]
    Audio(#[from] messeger_audio_engine::AudioError),
    #[error("socket error: {0}")]
    Io(#[from] std::io::Error),
    #[error("sdp error: {0}")]
    Sdp(String),
}

/// Video codec of an encoded frame (stage 2 screen sharing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    Vp8,
    H264,
}

/// One encoded video frame handed to the session.
#[derive(Debug, Clone)]
pub struct VideoPacket {
    pub codec: VideoCodec,
    /// RTP timestamp on the 90 kHz video clock.
    pub rtp_timestamp: u32,
    pub keyframe: bool,
    pub payload: Vec<u8>,
}

/// Cloneable, non-blocking handle to the session's video pipeline.
#[derive(Clone)]
pub struct VideoSender {
    tx: Arc<Mutex<SyncSender<VideoPacket>>>,
}

impl VideoSender {
    /// Queue a frame. Returns `false` when the session is gone or the queue is
    /// full; the caller must never block on video.
    pub fn send(&self, packet: VideoPacket) -> bool {
        self.tx
            .lock()
            .map(|tx| tx.try_send(packet).is_ok())
            .unwrap_or(false)
    }
}

enum Command {
    Volume(Option<u64>, u8),
    RemoteSdp { kind: SdpKind, sdp: String },
    RemoteIce(String),
    Stop,
}

/// A running call: owns the worker thread and the audio device session.
pub struct NativeCallSession {
    audio: Arc<AudioEngine>,
    commands: Mutex<Sender<Command>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    video: VideoSender,
    stopped: AtomicBool,
    ice_state: Arc<AtomicU8>,
    current_rms: Arc<AtomicU32>,
    peak_rms: Arc<AtomicU32>,
}

impl NativeCallSession {
    /// Bind the media socket, start the audio engine and spawn the worker.
    pub fn start(
        config: NativeCallConfig,
        audio: Arc<AudioEngine>,
        on_event: Arc<dyn Fn(NativeCallEvent) + Send + Sync + 'static>,
    ) -> Result<Self, NativeCallError> {
        let bind = config
            .bind_addr
            .unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)));
        let socket = UdpSocket::bind(bind)?;
        socket.set_nonblocking(true)?;
        let local = socket.local_addr()?;

        let playback = Arc::new(Mutex::new(PlaybackBuffer::default()));
        let (packet_tx, packet_rx) = mpsc::sync_channel::<Vec<u8>>(AUDIO_QUEUE);
        let (video_tx, video_rx) = mpsc::sync_channel::<VideoPacket>(VIDEO_QUEUE);

        let errors = Arc::clone(&on_event);
        audio.start_call_audio(
            Arc::clone(&playback),
            Arc::new(move |packet: Vec<u8>| {
                // A stalled worker must never block the capture thread.
                let _ = packet_tx.try_send(packet);
            }),
            Arc::new(|_level: AudioLevel| {}),
            Arc::new(move |message: String| errors(NativeCallEvent::Error(message))),
        )?;

        let ice_state = Arc::new(AtomicU8::new(NativeIceState::New.as_u8()));
        let current_rms = Arc::new(AtomicU32::new(0));
        let peak_rms = Arc::new(AtomicU32::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let worker = Worker {
            mode: config.mode,
            config,
            local,
            socket,
            rtc: Rtc::new(Instant::now()),
            audio: Arc::clone(&audio),
            playback,
            on_event,
            mixer: Mixer::new(),
            volumes: HashMap::new(),
            packets: packet_rx,
            video: video_rx,
            commands: None,
            audio_mid: None,
            pending_offer: None,
            audio_elapsed: Duration::ZERO,
            first_packet: true,
            video_mid: None,
            mid_kinds: HashMap::new(),
            mid_tracks: HashMap::new(),
            next_track: 1,
            ice_state: Arc::clone(&ice_state),
            current_rms: Arc::clone(&current_rms),
            peak_rms: Arc::clone(&peak_rms),
            stop_flag: Arc::clone(&stop_flag),
            next_mix: Instant::now() + MIX_PERIOD,
            last_level: Instant::now(),
        };
        let (command_tx, command_rx) = mpsc::channel();
        let handle = match thread::Builder::new()
            .name("svyaz-native-call".to_owned())
            .spawn(move || {
                let mut worker = worker;
                worker.commands = Some(command_rx);
                worker.run();
            }) {
            Ok(handle) => handle,
            Err(err) => {
                // The audio path was already started; without this rollback it
                // would hold the microphone/speakers until the engine drops.
                audio.stop_call_audio();
                return Err(NativeCallError::Io(std::io::Error::other(err)));
            }
        };

        Ok(Self {
            audio,
            commands: Mutex::new(command_tx),
            thread: Mutex::new(Some(handle)),
            video: VideoSender {
                tx: Arc::new(Mutex::new(video_tx)),
            },
            stopped: AtomicBool::new(false),
            ice_state,
            current_rms,
            peak_rms,
        })
    }

    /// Feed a remote offer or answer into the session.
    pub fn apply_remote_sdp(&self, kind: SdpKind, sdp: String) -> Result<(), NativeCallError> {
        self.send(Command::RemoteSdp { kind, sdp })
    }

    /// Trickle in a remote ICE candidate (`candidate:...` or `a=candidate:...`).
    pub fn add_remote_ice(&self, candidate: String) -> Result<(), NativeCallError> {
        self.send(Command::RemoteIce(candidate))
    }

    /// Mute/unmute the outgoing audio. The engine stops emitting Opus packets
    /// while muted, so nothing but comfort noise ever leaves the socket.
    pub fn set_muted(&self, muted: bool) {
        self.audio.set_call_muted(muted);
    }

    /// None selects the single remote speaker in a direct call.
    pub fn set_volume(&self, peer: Option<u64>, percent: u8) {
        let _ = self.send(Command::Volume(peer, percent.min(200)));
    }

    /// Handle for the (stage 2) video pipeline.
    pub fn video_sender(&self) -> VideoSender {
        self.video.clone()
    }

    /// Current ICE state.
    pub fn ice_state(&self) -> NativeIceState {
        NativeIceState::from_u8(self.ice_state.load(Ordering::SeqCst))
    }

    /// `true` from the first connected state until the session is stopped.
    pub fn is_connected(&self) -> bool {
        matches!(
            self.ice_state(),
            NativeIceState::Connected | NativeIceState::Completed
        )
    }

    /// Root-mean-square of the last remote audio frame pushed to playback.
    pub fn incoming_rms(&self) -> f32 {
        f32::from_bits(self.current_rms.load(Ordering::Relaxed))
    }

    /// Highest remote audio RMS seen since the session started.
    pub fn peak_incoming_rms(&self) -> f32 {
        f32::from_bits(self.peak_rms.load(Ordering::Relaxed))
    }

    /// Stop the media worker and release the microphone/speakers. Idempotent.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Ok(tx) = self.commands.lock() {
            let _ = tx.send(Command::Stop);
        }
        let handle = self.thread.lock().ok().and_then(|mut slot| slot.take());
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        self.audio.stop_call_audio();
    }

    fn send(&self, command: Command) -> Result<(), NativeCallError> {
        let tx = self.commands.lock().map_err(|_| NativeCallError::Stopped)?;
        tx.send(command).map_err(|_| NativeCallError::Stopped)
    }
}

impl Drop for NativeCallSession {
    fn drop(&mut self) {
        self.stop();
    }
}

type EventSink = Arc<dyn Fn(NativeCallEvent) + Send + Sync + 'static>;

struct Worker {
    mode: CallMode,
    config: NativeCallConfig,
    local: SocketAddr,
    socket: UdpSocket,
    rtc: Rtc,
    audio: Arc<AudioEngine>,
    playback: Arc<Mutex<PlaybackBuffer>>,
    on_event: EventSink,
    mixer: Mixer,
    volumes: HashMap<Option<u64>, u8>,
    packets: Receiver<Vec<u8>>,
    video: Receiver<VideoPacket>,
    commands: Option<Receiver<Command>>,
    audio_mid: Option<Mid>,
    pending_offer: Option<SdpPendingOffer>,
    audio_elapsed: Duration,
    first_packet: bool,
    video_mid: Option<Mid>,
    mid_kinds: HashMap<Mid, MediaKind>,
    mid_tracks: HashMap<Mid, TrackKey>,
    next_track: TrackKey,
    ice_state: Arc<AtomicU8>,
    current_rms: Arc<AtomicU32>,
    peak_rms: Arc<AtomicU32>,
    stop_flag: Arc<AtomicBool>,
    next_mix: Instant,
    last_level: Instant,
}

impl Worker {
    fn emit(&self, event: NativeCallEvent) {
        (self.on_event)(event);
    }

    fn run(&mut self) {
        if let Err(error) = self.setup() {
            self.emit(NativeCallEvent::Error(error));
            self.audio.stop_call_audio();
            return;
        }
        while !self.stop_flag.load(Ordering::SeqCst) {
            if !self.drain_commands() {
                break;
            }
            if !self.pump_rtc() {
                break;
            }
            self.write_audio();
            self.write_video();
            self.mix_playback();
            thread::sleep(TICK);
        }
    }

    /// Gather candidates, prime the ICE agent and (for the caller) offer audio.
    fn setup(&mut self) -> Result<(), String> {
        let stun = stun_server(&self.config.ice_servers);
        // A `0.0.0.0` bind has no host candidate: resolve the real egress IP
        // instead of advertising the unspecified address.
        let local_host = local_host_addr(self.local, stun, self.config.include_loopback);
        let mut host_added = false;

        if let Some(addr) = local_host {
            if self.config.include_loopback || !addr.ip().is_loopback() {
                let candidate =
                    Candidate::host(addr, Protocol::Udp).map_err(|err| err.to_string())?;
                if let Some(candidate) = self.rtc.add_local_candidate(candidate) {
                    host_added = true;
                    let line = candidate.to_sdp_string();
                    self.emit(NativeCallEvent::LocalIce { candidate: line });
                }
            }
        }

        if let Some(server) = stun {
            // The Binding request goes out of the real media socket so the
            // server reports the address peers will actually see.
            let stop = Arc::clone(&self.stop_flag);
            if let Ok(reflexive) =
                stun_binding(&self.socket, server, || stop.load(Ordering::SeqCst))
            {
                let base = local_host.unwrap_or_else(|| {
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.local.port())
                });
                let candidate = Candidate::server_reflexive(reflexive, base, Protocol::Udp)
                    .map_err(|err| err.to_string())?;
                if let Some(candidate) = self.rtc.add_local_candidate(candidate) {
                    host_added = true;
                    let line = candidate.to_sdp_string();
                    self.emit(NativeCallEvent::LocalIce { candidate: line });
                }
            }
        }

        if !host_added {
            return Err(
                "no usable ICE candidate: bind a concrete address or add a stun: server".to_owned(),
            );
        }

        // Without this first timeout the ICE checklist never starts (see the
        // `Input::Timeout` note in AGENTS.md).
        self.rtc
            .handle_input(Input::Timeout(Instant::now()))
            .map_err(|err| err.to_string())?;

        if self.mode == CallMode::PeerOfferer {
            self.create_offer()?;
        }
        Ok(())
    }

    fn create_offer(&mut self) -> Result<(), String> {
        let mut api = self.rtc.sdp_api();
        let mid = api.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let (offer, pending) = api
            .apply()
            .ok_or_else(|| "str0m produced no offer".to_owned())?;
        self.audio_mid = Some(mid);
        self.pending_offer = Some(pending);
        self.emit(NativeCallEvent::LocalSdp {
            kind: SdpKind::Offer,
            sdp: offer.to_sdp_string(),
        });
        Ok(())
    }

    fn accept_offer(&mut self, sdp: &str) -> Result<(), String> {
        let offer = SdpOffer::from_sdp_string(sdp).map_err(|err| err.to_string())?;
        let answer = self
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|err| err.to_string())?;
        self.emit(NativeCallEvent::LocalSdp {
            kind: SdpKind::Answer,
            sdp: answer.to_sdp_string(),
        });
        Ok(())
    }

    fn apply_answer(&mut self, sdp: &str) -> Result<(), String> {
        let answer = SdpAnswer::from_sdp_string(sdp).map_err(|err| err.to_string())?;
        let pending = self
            .pending_offer
            .take()
            .ok_or_else(|| "no local offer is pending an answer".to_owned())?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    /// `false` means the worker must exit.
    fn drain_commands(&mut self) -> bool {
        loop {
            let Some(commands) = self.commands.as_ref() else {
                return false;
            };
            let command = match commands.try_recv() {
                Ok(command) => command,
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => return false,
            };
            match command {
                Command::RemoteSdp { kind, sdp } => {
                    let result = match kind {
                        SdpKind::Offer => self.accept_offer(&sdp),
                        SdpKind::Answer => self.apply_answer(&sdp),
                    };
                    if let Err(error) = result {
                        self.emit(NativeCallEvent::Error(error));
                    }
                }
                Command::RemoteIce(candidate) => {
                    let line = candidate.trim().trim_start_matches("a=");
                    match Candidate::from_sdp_string(line) {
                        Ok(candidate) => {
                            self.rtc.add_remote_candidate(candidate);
                        }
                        Err(err) => self.emit(NativeCallEvent::Error(err.to_string())),
                    }
                }
                Command::Volume(peer, percent) => {
                    if percent == 100 {
                        self.volumes.remove(&peer);
                    } else {
                        self.volumes.insert(peer, percent);
                    }
                    for (&mid, &track) in &self.mid_tracks {
                        self.mixer.set_volume(track, self.volume_for(mid));
                    }
                }
                Command::Stop => return false,
            }
        }
    }

    /// `false` means the worker must exit.
    fn pump_rtc(&mut self) -> bool {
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
                        return false;
                    }
                }
                Ok(Output::Event(event)) => self.handle_event(event),
                Err(_) => return false,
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
                return false;
            }
        }
        true
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::IceConnectionStateChange(state) => {
                let mapped = match state {
                    IceConnectionState::New => NativeIceState::New,
                    IceConnectionState::Checking => NativeIceState::Checking,
                    IceConnectionState::Connected => NativeIceState::Connected,
                    IceConnectionState::Completed => NativeIceState::Completed,
                    IceConnectionState::Disconnected => NativeIceState::Disconnected,
                };
                self.ice_state.store(mapped.as_u8(), Ordering::SeqCst);
                self.emit(NativeCallEvent::IceState(mapped));
            }
            Event::MediaAdded(added) => {
                self.mid_kinds.insert(added.mid, added.kind);
                if added.direction.is_sending() {
                    if added.kind.is_audio() && self.audio_mid.is_none() {
                        self.audio_mid = Some(added.mid);
                    }
                    if added.kind.is_video() && self.video_mid.is_none() {
                        self.video_mid = Some(added.mid);
                    }
                } else if let Some(track) = self.mid_tracks.remove(&added.mid) {
                    // The m-line turned receive-only/inactive: stop mixing it.
                    self.mixer.remove_track(track);
                }
            }
            Event::MediaChanged(changed) => {
                // A re-negotiation can stop a remote track without removing the
                // m-line. Drop its decoder/mixer state so the participant stops
                // occupying a slot (and audio from a stale buffer is silenced).
                if !changed.direction.is_receiving() {
                    if let Some(track) = self.mid_tracks.remove(&changed.mid) {
                        self.mixer.remove_track(track);
                    }
                }
                let kind = self.mid_kinds.get(&changed.mid).copied();
                if kind.map(|kind| kind.is_audio()).unwrap_or(false) {
                    if changed.direction.is_sending() {
                        self.audio_mid = Some(changed.mid);
                    } else if self.audio_mid == Some(changed.mid) {
                        self.audio_mid = None;
                    }
                }
                if kind.map(|kind| kind.is_video()).unwrap_or(false) {
                    if changed.direction.is_sending() {
                        self.video_mid = Some(changed.mid);
                    } else if self.video_mid == Some(changed.mid) {
                        self.video_mid = None;
                    }
                }
            }
            Event::MediaData(data) => {
                let Some(kind) = self.mid_kinds.get(&data.mid).copied() else {
                    return;
                };
                if !kind.is_audio() {
                    // Video is decoded by the shell on stage 2.
                    return;
                }
                let track = match self.mid_tracks.get(&data.mid) {
                    Some(track) => *track,
                    None => {
                        let track = self.next_track;
                        self.next_track += 1;
                        self.mid_tracks.insert(data.mid, track);
                        track
                    }
                };
                let seq = data.seq_range.start().as_u16();
                let new_track = !self.mixer.has_track(track);
                let _ = self.mixer.push_packet(track, seq, &data.data);
                if new_track {
                    self.mixer.set_volume(track, self.volume_for(data.mid));
                }
            }
            _ => {}
        }
    }

    fn write_audio(&mut self) {
        let Some(mid) = self.audio_mid else {
            // No negotiated m-line yet: keep draining so a bounded queue does
            // not fill up with stale speech before the call connects.
            self.drain_audio_packets();
            return;
        };
        let Some(pt) = self
            .rtc
            .codec_config()
            .find(|params| params.spec().codec == Codec::Opus)
            .map(|params| params.pt())
        else {
            self.drain_audio_packets();
            return;
        };
        while let Ok(payload) = self.packets.try_recv() {
            let media_time = MediaTime::from(self.audio_elapsed);
            let talkspurt = self.first_packet;
            let Some(writer) = self.rtc.writer(mid) else {
                // Media is not ready yet; the packet is stale by the time it
                // would become writable, so drop it instead of growing a queue.
                continue;
            };
            let _ =
                writer
                    .start_of_talkspurt(talkspurt)
                    .write(pt, Instant::now(), media_time, payload);
            self.first_packet = false;
            // One Opus frame is 20 ms, i.e. 960 samples on the 48 kHz clock.
            self.audio_elapsed += Duration::from_millis(20);
        }
    }

    fn drain_audio_packets(&mut self) {
        while self.packets.try_recv().is_ok() {}
    }

    fn write_video(&mut self) {
        while let Ok(packet) = self.video.try_recv() {
            let Some(mid) = self.video_mid else {
                continue;
            };
            let codec = match packet.codec {
                VideoCodec::Vp8 => Codec::Vp8,
                VideoCodec::H264 => Codec::H264,
            };
            let Some(pt) = self
                .rtc
                .codec_config()
                .find(|params| params.spec().codec == codec)
                .map(|params| params.pt())
            else {
                continue;
            };
            let Some(writer) = self.rtc.writer(mid) else {
                continue;
            };
            // The RTP timestamp is already on the 90 kHz video clock; pass it
            // through untouched instead of round-tripping through microseconds.
            let media_time = MediaTime::new(u64::from(packet.rtp_timestamp), Frequency::NINETY_KHZ);
            let _ = writer.start_of_talkspurt(packet.keyframe).write(
                pt,
                Instant::now(),
                media_time,
                packet.payload,
            );
        }
    }

    fn volume_for(&self, mid: Mid) -> u8 {
        let peer = if self.mode == CallMode::SfuParticipant {
            self.rtc.media(mid).and_then(|media| {
                media
                    .stream_id()
                    .strip_prefix("svyaz-")?
                    .parse::<u64>()
                    .ok()
            })
        } else {
            None
        };
        self.volumes.get(&peer).copied().unwrap_or(100)
    }

    fn mix_playback(&mut self) {
        let now = Instant::now();
        if now < self.next_mix {
            return;
        }
        // Advance by a fixed period instead of `last = now`, so a 4 ms worker
        // tick does not slowly stretch playback (20 -> 24 ms); after a long
        // stall, resynchronise rather than emitting a burst of catch-up frames.
        self.next_mix += MIX_PERIOD;
        if now.saturating_duration_since(self.next_mix) > MAX_MIX_LAG {
            self.next_mix = now + MIX_PERIOD;
        }

        let mut frame = [0.0f32; CALL_FRAME_SAMPLES];
        self.mixer.mix_frame_20ms(&mut frame);
        if self.mixer.track_count() == 0 {
            return;
        }

        let mut energy = 0.0f64;
        for sample in frame {
            energy += f64::from(sample) * f64::from(sample);
        }
        let rms = (energy / CALL_FRAME_SAMPLES as f64).sqrt() as f32;
        self.current_rms.store(rms.to_bits(), Ordering::Relaxed);
        self.peak_rms.fetch_max(rms.to_bits(), Ordering::Relaxed);

        if let Ok(mut playback) = self.playback.lock() {
            playback.push_samples(&frame);
        }

        if now.duration_since(self.last_level) >= LEVEL_PERIOD {
            self.last_level = now;
            self.emit(NativeCallEvent::AudioLevel(AudioLevel {
                rms,
                peak: f32::from_bits(self.peak_rms.load(Ordering::Relaxed)),
                vad: 0.0,
                denoised: false,
            }));
        }
    }
}

/// First resolvable `stun:` URL from the configured ICE servers.
fn stun_server(servers: &[IceServerConfig]) -> Option<SocketAddr> {
    servers
        .iter()
        .flat_map(|server| server.urls.iter())
        .filter(|url| url.trim_start().to_ascii_lowercase().starts_with("stun:"))
        .find_map(|url| resolve_server_url(url).ok())
}

/// Address to advertise in a `host` candidate.
///
/// A socket bound to `0.0.0.0` has no usable address. Probe the routing table
/// with a throwaway UDP socket (`connect` selects a source IP without sending
/// a packet) and combine that IP with the real media port. Loopback-only calls
/// fall back to `127.0.0.1`.
fn local_host_addr(
    local: SocketAddr,
    stun: Option<SocketAddr>,
    include_loopback: bool,
) -> Option<SocketAddr> {
    if !local.ip().is_unspecified() {
        return Some(local);
    }
    if include_loopback {
        return Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            local.port(),
        ));
    }

    let target = stun.unwrap_or_else(|| SocketAddr::from(([8, 8, 8, 8], 53)));
    let bind: SocketAddr = if target.is_ipv4() {
        SocketAddr::from(([0, 0, 0, 0], 0))
    } else {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    };
    let probe = UdpSocket::bind(bind).ok()?;
    probe.connect(target).ok()?;
    let ip = probe.local_addr().ok()?.ip();
    if ip.is_unspecified() {
        return None;
    }
    Some(SocketAddr::new(ip, local.port()))
}
