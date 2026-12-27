//! Minimal STUN/TURN relay (RFC 5389 + RFC 5766).
//!
//! Only what a browser needs to traverse a symmetric NAT is implemented:
//!
//! * STUN Binding (public reflexive address);
//! * TURN Allocate / Refresh / CreatePermission / ChannelBind (long-term
//!   credentials with `MESSAGE-INTEGRITY`), Send/Data indications and
//!   ChannelData framing.
//!
//! Credentials use the same TURN REST scheme as coturn's `use-auth-secret`
//! mode, so the relay hands out `username = "<unix_expiry>:<user_id>"` and
//! `credential = base64(HMAC-SHA1(secret, username))`. The long-term key is
//! `MD5(username:realm:password)` where `password` is that credential.
//!
//! Nonces are stateless HMAC tokens bound to `(time_bucket, source_ip)` with a
//! ±10-minute acceptance window, so unauthenticated probes consume zero state.
//! An explicit per-IP token bucket caps unauthenticated STUN/401 replies against
//! UDP amplification. Client and relay sockets are multiplexed on a dedicated
//! single-threaded Tokio runtime (`tokio::net::UdpSocket`), avoiding 50 ms poll
//! jitter and O(N) syscalls per packet.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{
    IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener, UdpSocket as StdUdpSocket,
};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use rand::RngCore;
use sha1::Sha1;
use thiserror::Error;
use tokio::net::UdpSocket;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, LocalSet};
use tracing::{debug, info, warn};

use crate::stun::{
    build, error_attr, long_term_key, rest_credential, software_attr, try_encode_with_integrity,
    verify_integrity, xor_address_attr, StunMessage, ALLOCATE_ERROR, ALLOCATE_REQUEST,
    ALLOCATE_SUCCESS, ATTR_DATA, ATTR_LIFETIME, ATTR_NONCE, ATTR_REALM, ATTR_XOR_MAPPED_ADDRESS,
    ATTR_XOR_PEER_ADDRESS, ATTR_XOR_RELAYED_ADDRESS, BINDING_REQUEST, BINDING_SUCCESS,
    CHANNEL_BIND_ERROR, CHANNEL_BIND_REQUEST, CHANNEL_BIND_SUCCESS, CREATE_PERMISSION_ERROR,
    CREATE_PERMISSION_REQUEST, CREATE_PERMISSION_SUCCESS, DATA_INDICATION, REFRESH_ERROR,
    REFRESH_REQUEST, REFRESH_SUCCESS, SEND_INDICATION,
};

/// Allocations without a Refresh are dropped after ten minutes (RFC 5766 §2.2).
pub const ALLOCATION_LIFETIME_SECS: u32 = 600;
/// A permission belongs to one peer IP for five minutes.
pub const PERMISSION_LIFETIME: Duration = Duration::from_secs(300);
/// A bound channel lives ten minutes unless refreshed by another ChannelBind.
pub const CHANNEL_LIFETIME: Duration = Duration::from_secs(600);
/// TURN REST credentials (`TURN_SECRET` mode) are valid for 12 hours.
pub const DEFAULT_CREDENTIAL_TTL_SECS: u64 = 43_200;

/// Stateless nonce bucket size (1 minute) and acceptance radius (±10 minutes).
const NONCE_BUCKET_SECS: u64 = 60;
const NONCE_WINDOW_BUCKETS: u64 = 10;
const NONCE_DOMAIN: &[u8] = b"svyaz-turn-nonce-v1:";

/// Periodic table cleanup cadence (never run on every datagram).
const SWEEP_INTERVAL: Duration = Duration::from_secs(2);
/// Maximum datagrams drained from one socket before yielding to other sockets.
const PACKETS_PER_TURN: usize = 64;

/// Per-IP token bucket limits for unauthenticated STUN / 401 replies.
const RATE_LIMIT_MAX_IPS: usize = 4096;
const RATE_LIMIT_BURST: f64 = 60.0;
const RATE_LIMIT_REFILL_PER_SEC: f64 = 20.0;
const RATE_LIMIT_STALE_AFTER: Duration = Duration::from_secs(60);

const CHANNEL_MIN: u16 = 0x4000;
const CHANNEL_MAX: u16 = 0x4FFF;
const MAX_PERMISSIONS: usize = 64;
const MAX_CHANNELS: usize = 64;
/// A quiet TCP control connection is closed after two idle minutes.
const TURN_TCP_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Error)]
pub enum TurnError {
    #[error("turn socket: {0}")]
    Io(#[from] std::io::Error),
}

/// Everything the relay needs. `secret` is the TURN REST shared secret.
#[derive(Clone)]
pub struct TurnConfig {
    pub bind: SocketAddr,
    /// Address advertised in `XOR-RELAYED-ADDRESS`; defaults to the bound IP.
    pub public_ip: Option<IpAddr>,
    pub realm: String,
    pub secret: String,
    /// Relay sockets are bound inside this range so a static firewall rule is
    /// enough. When the range is exhausted new allocations are refused.
    pub relay_port_min: u16,
    pub relay_port_max: u16,
    /// Refuse peers in private / loopback / link-local ranges. Enabled by
    /// default; tests that relay over `127.0.0.1` turn it off.
    pub allow_private_peers: bool,
    pub max_allocations: usize,
    /// Credential lifetime handed to clients (`username` expiry).
    pub credential_ttl_secs: u64,
}

impl std::fmt::Debug for TurnConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnConfig")
            .field("bind", &self.bind)
            .field("public_ip", &self.public_ip)
            .field("realm", &self.realm)
            .field("secret", &"[REDACTED]")
            .field("relay_port_min", &self.relay_port_min)
            .field("relay_port_max", &self.relay_port_max)
            .field("allow_private_peers", &self.allow_private_peers)
            .field("max_allocations", &self.max_allocations)
            .field("credential_ttl_secs", &self.credential_ttl_secs)
            .finish()
    }
}

impl TurnConfig {
    pub fn new(bind: SocketAddr, realm: impl Into<String>, secret: impl Into<String>) -> Self {
        Self {
            bind,
            public_ip: None,
            realm: realm.into(),
            secret: secret.into(),
            relay_port_min: 49_152,
            relay_port_max: 49_252,
            allow_private_peers: false,
            max_allocations: 256,
            credential_ttl_secs: DEFAULT_CREDENTIAL_TTL_SECS,
        }
    }
}

/// Build the `(username, credential)` pair handed out in the ICE config.
pub fn rest_credentials(secret: &str, user_id: &str, ttl_secs: u64) -> (String, String) {
    let expiry = now_unix().saturating_add(ttl_secs);
    let username = format!("{expiry}:{user_id}");
    let credential = rest_credential(secret.as_bytes(), &username);
    (username, credential)
}

/// Bound TURN listener. Cloneable: the socket is handed out exactly once by
/// [`TurnServer::spawn`].
#[derive(Clone)]
pub struct TurnServer {
    config: TurnConfig,
    listen_addr: SocketAddr,
    socket: Arc<Mutex<Option<StdUdpSocket>>>,
    started: Arc<AtomicBool>,
}

/// Plain TCP ingress intended for a local TLS-terminating stream proxy. The
/// proxy must pass the raw TURN stream (no PROXY protocol header).
#[derive(Clone)]
pub struct TurnTcpServer {
    listen_addr: SocketAddr,
    target: SocketAddr,
    socket: Arc<Mutex<Option<StdTcpListener>>>,
    started: Arc<AtomicBool>,
}

impl TurnTcpServer {
    pub fn prepare(bind: SocketAddr, target: SocketAddr) -> std::io::Result<Self> {
        let socket = StdTcpListener::bind(bind)?;
        socket.set_nonblocking(true)?;
        let target = if target.ip().is_unspecified() {
            SocketAddr::new(
                if target.is_ipv4() {
                    IpAddr::V4(Ipv4Addr::LOCALHOST)
                } else {
                    IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
                },
                target.port(),
            )
        } else {
            target
        };
        Ok(Self {
            listen_addr: socket.local_addr()?,
            target,
            socket: Arc::new(Mutex::new(Some(socket))),
            started: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn spawn(&self) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(socket) = self.socket.lock().unwrap_or_else(|p| p.into_inner()).take() else {
            return;
        };
        let target = self.target;
        let _ = thread::Builder::new()
            .name("svyaz-turn-tcp".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        warn!("[turn] TCP runtime failed: {error}");
                        return;
                    }
                };
                runtime.block_on(LocalSet::new().run_until(async move {
                    let listener = match TcpListener::from_std(socket) {
                        Ok(listener) => listener,
                        Err(error) => {
                            warn!("[turn] TCP listener failed: {error}");
                            return;
                        }
                    };
                    let connection_slots = Arc::new(tokio::sync::Semaphore::new(256));
                    loop {
                        match listener.accept().await {
                            Ok((stream, _)) => {
                                if let Ok(slot) = Arc::clone(&connection_slots).try_acquire_owned()
                                {
                                    tokio::task::spawn_local(async move {
                                        let _slot = slot;
                                        if let Some(reservation) = bridge_tcp(stream, target).await
                                        {
                                            // Keep the 5-tuple unavailable until the TURN allocation
                                            // would have expired. This is bounded by connection_slots.
                                            tokio::time::sleep(Duration::from_secs(u64::from(
                                                ALLOCATION_LIFETIME_SECS,
                                            )))
                                            .await;
                                            drop(reservation);
                                        }
                                    });
                                }
                            }
                            Err(error) => warn!("[turn] TCP accept failed: {error}"),
                        }
                    }
                }));
            });
    }
}

/// Bridge one raw TURN-over-TCP stream to an isolated local UDP 5-tuple. No
/// PROXY header is expected or consumed; nginx stream TLS termination forwards
/// the first byte as the first STUN/ChannelData frame byte.
async fn bridge_tcp(stream: TcpStream, target: SocketAddr) -> Option<Arc<UdpSocket>> {
    let local = match UdpSocket::bind(if target.is_ipv6() {
        "[::1]:0"
    } else {
        "127.0.0.1:0"
    })
    .await
    {
        Ok(socket) => socket,
        Err(error) => {
            debug!("[turn] TCP bridge UDP bind failed: {error}");
            return None;
        }
    };
    if local.connect(target).await.is_err() {
        return None;
    }
    let local = Arc::new(local);
    let allocated = Arc::new(AtomicBool::new(false));
    let (activity_tx, mut activity_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (mut reader, mut writer) = tokio::io::split(stream);
    let input_socket = Arc::clone(&local);
    let input_activity = activity_tx.clone();
    let mut input = tokio::task::spawn_local(async move {
        while let Ok(Some(frame)) = read_turn_frame(&mut reader).await {
            if input_socket.send(&frame).await.is_err() {
                break;
            }
            let _ = input_activity.try_send(());
        }
    });
    let output_socket = Arc::clone(&local);
    let output_allocated = Arc::clone(&allocated);
    let output_activity = activity_tx;
    let mut output = tokio::task::spawn_local(async move {
        let mut buffer = vec![0u8; 65_535];
        while let Ok(length) = output_socket.recv(&mut buffer).await {
            if StunMessage::parse(&buffer[..length])
                .is_ok_and(|message| message.typ == ALLOCATE_SUCCESS)
            {
                output_allocated.store(true, Ordering::SeqCst);
            }
            let frame = tcp_frame(&buffer[..length]);
            if tokio::io::AsyncWriteExt::write_all(&mut writer, &frame)
                .await
                .is_err()
            {
                break;
            }
            let _ = output_activity.try_send(());
        }
    });
    let idle = tokio::time::sleep(TURN_TCP_IDLE_TIMEOUT);
    tokio::pin!(idle);
    loop {
        tokio::select! {
            _ = &mut input => { output.abort(); break; }
            _ = &mut output => { input.abort(); break; }
            _ = &mut idle => { input.abort(); output.abort(); break; }
            activity = activity_rx.recv() => match activity {
                Some(()) => idle.as_mut().reset(tokio::time::Instant::now() + TURN_TCP_IDLE_TIMEOUT),
                None => { input.abort(); output.abort(); break; }
            }
        }
    }
    allocated.load(Ordering::SeqCst).then_some(local)
}

fn tcp_frame(packet: &[u8]) -> Vec<u8> {
    if packet.len() >= 4 && packet[0] & 0xC0 == 0x40 {
        let length = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
        if packet.len() >= 4 + length {
            let padded = (length + 3) & !3;
            let mut frame = vec![0u8; 4 + padded];
            frame[..4 + length].copy_from_slice(&packet[..4 + length]);
            return frame;
        }
    }
    packet.to_vec()
}

async fn read_turn_frame<R>(stream: &mut R) -> std::io::Result<Option<Vec<u8>>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut header = [0u8; 4];
    match tokio::io::AsyncReadExt::read_exact(stream, &mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let length = if header[0] & 0xC0 == 0x40 {
        let payload = usize::from(u16::from_be_bytes([header[2], header[3]]));
        (payload + 3) & !3
    } else {
        if header[0] & 0xC0 != 0 {
            return Ok(None);
        }
        // STUN header is 20 bytes; first four bytes include type and length.
        let body = usize::from(u16::from_be_bytes([header[2], header[3]]));
        if body > 65_515 || body % 4 != 0 {
            return Ok(None);
        }
        let mut frame = vec![0u8; 20 + body];
        frame[..4].copy_from_slice(&header);
        tokio::io::AsyncReadExt::read_exact(stream, &mut frame[4..]).await?;
        return Ok(Some(frame));
    };
    if length > 65_531 {
        return Ok(None);
    }
    let mut frame = vec![0u8; 4 + length];
    frame[..4].copy_from_slice(&header);
    tokio::io::AsyncReadExt::read_exact(stream, &mut frame[4..]).await?;
    Ok(Some(frame))
}

impl std::fmt::Debug for TurnServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnServer")
            .field("listen_addr", &self.listen_addr)
            .field("realm", &self.config.realm)
            // Never print the secret.
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

impl TurnServer {
    pub fn prepare(config: TurnConfig) -> Result<Self, TurnError> {
        let socket = StdUdpSocket::bind(config.bind)?;
        socket.set_nonblocking(true)?;
        let listen_addr = socket.local_addr()?;
        Ok(Self {
            config,
            listen_addr,
            socket: Arc::new(Mutex::new(Some(socket))),
            started: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn public_ip(&self) -> Option<IpAddr> {
        self.config.public_ip
    }

    pub fn realm(&self) -> &str {
        &self.config.realm
    }

    /// Start the worker thread. Calling it twice is a no-op.
    pub fn spawn(&self) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(socket) = self
            .socket
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        else {
            return;
        };
        let config = self.config.clone();
        let listen = self.listen_addr;
        thread::Builder::new()
            .name("svyaz-turn".to_string())
            .spawn(move || run_worker(config, socket, listen))
            .ok();
    }
}

// ---------------------------------------------------------------------------
// Stateless HMAC nonces & per-IP unauthenticated rate limiter
// ---------------------------------------------------------------------------

fn compute_nonce_mac(secret: &[u8], bucket: u64, source_ip: IpAddr) -> Hmac<Sha1> {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("hmac accepts any key length");
    mac.update(NONCE_DOMAIN);
    mac.update(&bucket.to_be_bytes());
    match source_ip {
        IpAddr::V4(v4) => {
            mac.update(&[4u8]);
            mac.update(&v4.octets());
        }
        IpAddr::V6(v6) => {
            mac.update(&[6u8]);
            mac.update(&v6.octets());
        }
    }
    mac
}

/// Produce a stateless HMAC nonce bound to `(time_bucket, source_ip)`.
pub fn make_nonce(secret: &[u8], source_ip: IpAddr, now_unix_secs: u64) -> String {
    let bucket = now_unix_secs / NONCE_BUCKET_SECS;
    let mac = compute_nonce_mac(secret, bucket, source_ip);
    let tag = mac.finalize().into_bytes();
    format!("{bucket:x}:{}", hex::encode(tag))
}

/// Verify a stateless HMAC nonce for `source_ip` within the ±10-minute window.
pub fn verify_nonce(secret: &[u8], source_ip: IpAddr, nonce: &str, now_unix_secs: u64) -> bool {
    let Some((bucket_hex, tag_hex)) = nonce.split_once(':') else {
        return false;
    };
    let Ok(bucket) = u64::from_str_radix(bucket_hex, 16) else {
        return false;
    };
    let current_bucket = now_unix_secs / NONCE_BUCKET_SECS;
    if bucket.abs_diff(current_bucket) > NONCE_WINDOW_BUCKETS {
        return false;
    }
    let Ok(tag) = hex::decode(tag_hex) else {
        return false;
    };
    if tag.len() != 20 {
        return false;
    }
    let mac = compute_nonce_mac(secret, bucket, source_ip);
    mac.verify_slice(&tag).is_ok()
}

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

struct UnauthRateLimiter {
    buckets: HashMap<IpAddr, TokenBucket>,
    max_ips: usize,
    capacity: f64,
    refill_per_sec: f64,
}

impl UnauthRateLimiter {
    fn new(max_ips: usize, capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            buckets: HashMap::new(),
            max_ips,
            capacity,
            refill_per_sec,
        }
    }

    fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        if let Some(bucket) = self.buckets.get_mut(&ip) {
            let elapsed = now.saturating_duration_since(bucket.last_refill);
            bucket.tokens =
                (bucket.tokens + elapsed.as_secs_f64() * self.refill_per_sec).min(self.capacity);
            bucket.last_refill = now;
            if bucket.tokens >= 1.0 {
                bucket.tokens -= 1.0;
                return true;
            }
            return false;
        }

        if self.buckets.len() >= self.max_ips {
            self.sweep(now);
            if self.buckets.len() >= self.max_ips {
                // Table is saturated with active distinct IPs: fail closed to
                // bound both memory and UDP amplification under spoofed floods.
                return false;
            }
        }

        self.buckets.insert(
            ip,
            TokenBucket {
                tokens: (self.capacity - 1.0).max(0.0),
                last_refill: now,
            },
        );
        true
    }

    fn sweep(&mut self, now: Instant) {
        self.buckets.retain(|_, bucket| {
            now.saturating_duration_since(bucket.last_refill) <= RATE_LIMIT_STALE_AFTER
        });
    }
}

// ---------------------------------------------------------------------------
// Worker runtime (single-threaded Tokio + LocalSet)
// ---------------------------------------------------------------------------

struct Allocation {
    id: u64,
    relay: Arc<UdpSocket>,
    reader_task: JoinHandle<()>,
    username: String,
    expires: Instant,
    permissions: HashMap<IpAddr, Instant>,
    channels: HashMap<u16, Instant>,
    channel_peers: HashMap<u16, SocketAddr>,
    peer_channels: HashMap<SocketAddr, u16>,
}

impl Drop for Allocation {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

impl Allocation {
    fn allow_peer(&mut self, peer: SocketAddr, now: Instant) -> bool {
        let ip = peer.ip();
        if !self.permissions.contains_key(&ip) && self.permissions.len() >= MAX_PERMISSIONS {
            self.permissions.retain(|_, until| *until > now);
            if self.permissions.len() >= MAX_PERMISSIONS {
                return false;
            }
        }
        self.permissions.insert(ip, now + PERMISSION_LIFETIME);
        true
    }

    fn has_permission(&self, peer: SocketAddr, now: Instant) -> bool {
        self.permissions
            .get(&peer.ip())
            .is_some_and(|until| *until > now)
    }

    fn bind_channel(&mut self, number: u16, peer: SocketAddr, now: Instant) -> bool {
        if !self.channels.contains_key(&number) && self.channels.len() >= MAX_CHANNELS {
            self.channels.retain(|_, until| *until > now);
            self.channel_peers
                .retain(|n, _| self.channels.contains_key(n));
            self.peer_channels
                .retain(|_, n| self.channels.contains_key(n));
            if self.channels.len() >= MAX_CHANNELS {
                return false;
            }
        }
        let ip = peer.ip();
        if !self.permissions.contains_key(&ip) && self.permissions.len() >= MAX_PERMISSIONS {
            self.permissions.retain(|_, until| *until > now);
            if self.permissions.len() >= MAX_PERMISSIONS {
                return false;
            }
        }
        if let Some(old) = self.channel_peers.insert(number, peer) {
            self.peer_channels.remove(&old);
        }
        if let Some(old) = self.peer_channels.insert(peer, number) {
            if old != number {
                self.channels.remove(&old);
                self.channel_peers.remove(&old);
            }
        }
        self.channels.insert(number, now + CHANNEL_LIFETIME);
        self.permissions.insert(ip, now + PERMISSION_LIFETIME);
        true
    }

    fn channel_peer(&self, number: u16, now: Instant) -> Option<SocketAddr> {
        if self.channels.get(&number).is_some_and(|until| *until > now) {
            self.channel_peers.get(&number).copied()
        } else {
            None
        }
    }

    fn peer_channel(&self, peer: SocketAddr, now: Instant) -> Option<u16> {
        let number = *self.peer_channels.get(&peer)?;
        if self.channels.get(&number).is_some_and(|until| *until > now) {
            Some(number)
        } else {
            None
        }
    }
}

struct TurnState {
    allocations: HashMap<SocketAddr, Allocation>,
    rate_limiter: UnauthRateLimiter,
    round_robin: u16,
    next_alloc_id: u64,
}

impl TurnState {
    fn new() -> Self {
        Self {
            allocations: HashMap::new(),
            rate_limiter: UnauthRateLimiter::new(
                RATE_LIMIT_MAX_IPS,
                RATE_LIMIT_BURST,
                RATE_LIMIT_REFILL_PER_SEC,
            ),
            round_robin: next_port_seed(),
            next_alloc_id: 1,
        }
    }
}

struct Outgoing {
    socket: Arc<UdpSocket>,
    dst: SocketAddr,
    payload: Vec<u8>,
}

fn run_worker(config: TurnConfig, std_socket: StdUdpSocket, listen: SocketAddr) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            warn!("[turn] failed to build tokio runtime: {err}");
            return;
        }
    };
    let local = LocalSet::new();
    runtime.block_on(local.run_until(run_async(config, std_socket, listen)));
}

async fn run_async(config: TurnConfig, std_socket: StdUdpSocket, listen: SocketAddr) {
    let socket = match UdpSocket::from_std(std_socket) {
        Ok(s) => Arc::new(s),
        Err(err) => {
            warn!("[turn] failed to wrap UDP socket: {err}");
            return;
        }
    };
    let state = Rc::new(RefCell::new(TurnState::new()));
    let mut buf = vec![0u8; 65_535];
    let mut sweep_interval = tokio::time::interval(SWEEP_INTERVAL);
    sweep_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    info!("[turn] worker started on udp://{listen}");

    loop {
        tokio::select! {
            biased;
            _ = sweep_interval.tick() => {
                let now = Instant::now();
                sweep(&mut state.borrow_mut(), now);
            }
            ready = socket.readable() => {
                if let Err(err) = ready {
                    warn!("[turn] socket readable failed: {err}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                let mut processed = 0usize;
                while processed < PACKETS_PER_TURN {
                    match socket.try_recv_from(&mut buf) {
                        Ok((len, source)) => {
                            processed += 1;
                            let now = Instant::now();
                            let packet = &buf[..len];
                            let outgoing = process_client_packet(
                                &socket,
                                &config,
                                &state,
                                packet,
                                source,
                                now,
                            );
                            if let Some(out) = outgoing {
                                let _ = out.socket.send_to(&out.payload, out.dst).await;
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err)
                            if matches!(
                                err.kind(),
                                ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused
                            ) =>
                        {
                            continue;
                        }
                        Err(err) => {
                            warn!("[turn] receive failed: {err}");
                            break;
                        }
                    }
                }
                if processed >= PACKETS_PER_TURN {
                    tokio::task::yield_now().await;
                }
            }
        }
    }
}

fn spawn_relay_reader(
    alloc_id: u64,
    client: SocketAddr,
    relay: Arc<UdpSocket>,
    main_socket: Arc<UdpSocket>,
    state: Rc<RefCell<TurnState>>,
) -> JoinHandle<()> {
    tokio::task::spawn_local(async move {
        let mut buf = vec![0u8; 65_535];
        loop {
            if relay.readable().await.is_err() {
                break;
            }
            let mut processed = 0usize;
            while processed < PACKETS_PER_TURN {
                match relay.try_recv_from(&mut buf) {
                    Ok((len, from)) => {
                        processed += 1;
                        let now = Instant::now();
                        let frame = {
                            let guard = state.borrow();
                            let Some(allocation) = guard.allocations.get(&client) else {
                                return;
                            };
                            if allocation.id != alloc_id {
                                return;
                            }
                            if !allocation.has_permission(from, now) {
                                debug!("[turn] drop peer {from} without permission");
                                continue;
                            }
                            let payload = &buf[..len];
                            encode_relay_to_client(allocation, from, payload, now)
                        };
                        if let Some(bytes) = frame {
                            let _ = main_socket.send_to(&bytes, client).await;
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(err)
                        if matches!(
                            err.kind(),
                            ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused
                        ) =>
                    {
                        continue;
                    }
                    Err(err) => {
                        debug!("[turn] relay recv for {client} failed: {err}");
                        break;
                    }
                }
            }
            if processed >= PACKETS_PER_TURN {
                tokio::task::yield_now().await;
            }
        }
    })
}

fn encode_relay_to_client(
    allocation: &Allocation,
    from: SocketAddr,
    payload: &[u8],
    now: Instant,
) -> Option<Vec<u8>> {
    if let Some(channel) = allocation.peer_channel(from, now) {
        let len = u16::try_from(payload.len()).ok()?;
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&channel.to_be_bytes());
        frame.extend_from_slice(&len.to_be_bytes());
        frame.extend_from_slice(payload);
        Some(frame)
    } else {
        // The transaction id of an indication is random; the peer never
        // checks it, but it must not be all zeroes.
        let txid = random_txid();
        let attrs = vec![
            xor_address_attr(ATTR_XOR_PEER_ADDRESS, from, &txid),
            (ATTR_DATA, payload.to_vec()),
        ];
        build(DATA_INDICATION, txid, attrs).try_encode().ok()
    }
}

fn sweep(state: &mut TurnState, now: Instant) {
    state.allocations.retain(|_, allocation| {
        if allocation.expires <= now {
            return false;
        }
        allocation.permissions.retain(|_, until| *until > now);
        allocation.channels.retain(|_, until| *until > now);
        allocation
            .channel_peers
            .retain(|number, _| allocation.channels.contains_key(number));
        allocation
            .peer_channels
            .retain(|_, number| allocation.channels.contains_key(number));
        true
    });
    state.rate_limiter.sweep(now);
}

fn process_client_packet(
    main_socket: &Arc<UdpSocket>,
    config: &TurnConfig,
    state: &Rc<RefCell<TurnState>>,
    packet: &[u8],
    source: SocketAddr,
    now: Instant,
) -> Option<Outgoing> {
    if packet.len() >= 4 && packet[0] & 0xC0 == 0x40 {
        let guard = state.borrow();
        return handle_channel_data(config, &guard.allocations, packet, source, now);
    }
    let message = StunMessage::parse(packet).ok()?;
    handle_stun(main_socket, config, state, message, packet, source, now)
}

fn handle_channel_data(
    config: &TurnConfig,
    allocations: &HashMap<SocketAddr, Allocation>,
    packet: &[u8],
    source: SocketAddr,
    now: Instant,
) -> Option<Outgoing> {
    if packet.len() < 4 {
        return None;
    }
    let channel = u16::from_be_bytes([packet[0], packet[1]]);
    let length = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    if packet.len() < 4 + length {
        return None;
    }
    let allocation = allocations.get(&source)?;
    let peer = allocation.channel_peer(channel, now)?;
    if !config.allow_private_peers && is_private_peer(peer) {
        return None;
    }
    if !allocation.has_permission(peer, now) {
        return None;
    }
    Some(Outgoing {
        socket: allocation.relay.clone(),
        dst: peer,
        payload: packet[4..4 + length].to_vec(),
    })
}

fn handle_stun(
    main_socket: &Arc<UdpSocket>,
    config: &TurnConfig,
    state: &Rc<RefCell<TurnState>>,
    message: StunMessage,
    raw: &[u8],
    source: SocketAddr,
    now: Instant,
) -> Option<Outgoing> {
    match message.typ {
        BINDING_REQUEST => {
            if !state.borrow_mut().rate_limiter.allow(source.ip(), now) {
                return None;
            }
            let txid = message.transaction_id;
            let attrs = vec![
                xor_address_attr(ATTR_XOR_MAPPED_ADDRESS, source, &txid),
                software_attr(),
            ];
            let payload = try_encode_with_integrity(BINDING_SUCCESS, txid, attrs, None).ok()?;
            Some(Outgoing {
                socket: main_socket.clone(),
                dst: source,
                payload,
            })
        }
        ALLOCATE_REQUEST => allocate(main_socket, config, state, &message, raw, source, now),
        REFRESH_REQUEST => refresh(main_socket, config, state, &message, raw, source, now),
        CREATE_PERMISSION_REQUEST => {
            create_permission(main_socket, config, state, &message, raw, source, now)
        }
        CHANNEL_BIND_REQUEST => {
            channel_bind(main_socket, config, state, &message, raw, source, now)
        }
        SEND_INDICATION => {
            let guard = state.borrow();
            let allocation = guard.allocations.get(&source)?;
            let peer = message.xor_peer_address()?;
            if !config.allow_private_peers && is_private_peer(peer) {
                return None;
            }
            if !allocation.has_permission(peer, now) {
                return None;
            }
            let data = message.data()?;
            Some(Outgoing {
                socket: allocation.relay.clone(),
                dst: peer,
                payload: data.to_vec(),
            })
        }
        other => {
            if !state.borrow_mut().rate_limiter.allow(source.ip(), now) {
                return None;
            }
            let txid = message.transaction_id;
            let payload = build(
                other | 0x0110,
                txid,
                vec![error_attr(400, "Bad Request"), software_attr()],
            )
            .try_encode()
            .ok()?;
            Some(Outgoing {
                socket: main_socket.clone(),
                dst: source,
                payload,
            })
        }
    }
}

fn allocate(
    main_socket: &Arc<UdpSocket>,
    config: &TurnConfig,
    state: &Rc<RefCell<TurnState>>,
    message: &StunMessage,
    raw: &[u8],
    source: SocketAddr,
    now: Instant,
) -> Option<Outgoing> {
    let auth = match authenticate(config, message, raw, source, state, now) {
        Auth::Ok(auth) => auth,
        Auth::Stale(key) => {
            return challenge_stale(main_socket, config, message, source, &key);
        }
        Auth::Denied => {
            return build_unauthorized(main_socket, config, state, message, source, now);
        }
    };

    let mut guard = state.borrow_mut();
    if !guard.allocations.contains_key(&source) && guard.allocations.len() >= config.max_allocations
    {
        return build_error(
            main_socket,
            source,
            message,
            ALLOCATE_ERROR,
            508,
            "Insufficient Capacity",
            Some(&auth.key),
        );
    }
    // Only UDP transport is supported.
    if message.requested_transport() != Some(17) {
        return build_error(
            main_socket,
            source,
            message,
            ALLOCATE_ERROR,
            442,
            "Unsupported Transport Protocol",
            Some(&auth.key),
        );
    }

    // A second Allocate from the same 5-tuple replaces the old allocation.
    guard.allocations.remove(&source);

    let bind_ip = match config.bind.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        other => other,
    };
    let (relay_std, relayed) = match bind_relay(config, bind_ip, &mut guard.round_robin) {
        Some(value) => value,
        None => {
            return build_error(
                main_socket,
                source,
                message,
                ALLOCATE_ERROR,
                508,
                "Insufficient Capacity",
                Some(&auth.key),
            );
        }
    };
    let relay = match UdpSocket::from_std(relay_std) {
        Ok(sock) => Arc::new(sock),
        Err(_) => {
            return build_error(
                main_socket,
                source,
                message,
                ALLOCATE_ERROR,
                508,
                "Insufficient Capacity",
                Some(&auth.key),
            );
        }
    };
    let relayed = match config.public_ip {
        Some(ip) => SocketAddr::new(ip, relayed.port()),
        None => relayed,
    };
    debug!(
        "[turn] allocate {} -> {relayed} for {} ({})",
        source, auth.username, auth.user_id
    );

    let alloc_id = guard.next_alloc_id;
    guard.next_alloc_id = guard.next_alloc_id.wrapping_add(1);
    let reader_task = spawn_relay_reader(
        alloc_id,
        source,
        relay.clone(),
        main_socket.clone(),
        Rc::clone(state),
    );
    guard.allocations.insert(
        source,
        Allocation {
            id: alloc_id,
            relay,
            reader_task,
            username: auth.username,
            expires: now + Duration::from_secs(u64::from(ALLOCATION_LIFETIME_SECS)),
            permissions: HashMap::new(),
            channels: HashMap::new(),
            channel_peers: HashMap::new(),
            peer_channels: HashMap::new(),
        },
    );

    let txid = message.transaction_id;
    let attrs = vec![
        xor_address_attr(ATTR_XOR_RELAYED_ADDRESS, relayed, &txid),
        xor_address_attr(ATTR_XOR_MAPPED_ADDRESS, source, &txid),
        (
            ATTR_LIFETIME,
            ALLOCATION_LIFETIME_SECS.to_be_bytes().to_vec(),
        ),
        software_attr(),
    ];
    let payload = try_encode_with_integrity(ALLOCATE_SUCCESS, txid, attrs, Some(&auth.key)).ok()?;
    Some(Outgoing {
        socket: main_socket.clone(),
        dst: source,
        payload,
    })
}

fn refresh(
    main_socket: &Arc<UdpSocket>,
    config: &TurnConfig,
    state: &Rc<RefCell<TurnState>>,
    message: &StunMessage,
    raw: &[u8],
    source: SocketAddr,
    now: Instant,
) -> Option<Outgoing> {
    let auth = match authenticate(config, message, raw, source, state, now) {
        Auth::Ok(auth) => auth,
        Auth::Stale(key) => {
            return challenge_stale(main_socket, config, message, source, &key);
        }
        Auth::Denied => {
            return build_unauthorized(main_socket, config, state, message, source, now);
        }
    };
    let mut guard = state.borrow_mut();
    let Some(allocation) = guard.allocations.get_mut(&source) else {
        return build_error(
            main_socket,
            source,
            message,
            REFRESH_ERROR,
            437,
            "Allocation Mismatch",
            Some(&auth.key),
        );
    };
    if allocation.username != auth.username {
        return build_error(
            main_socket,
            source,
            message,
            REFRESH_ERROR,
            441,
            "Wrong Credentials",
            Some(&auth.key),
        );
    }
    let requested = message.lifetime().unwrap_or(ALLOCATION_LIFETIME_SECS);
    let lifetime = if requested == 0 {
        guard.allocations.remove(&source);
        0
    } else {
        let lifetime = requested.min(ALLOCATION_LIFETIME_SECS);
        allocation.expires = now + Duration::from_secs(u64::from(lifetime));
        lifetime
    };
    let txid = message.transaction_id;
    let attrs = vec![
        (ATTR_LIFETIME, lifetime.to_be_bytes().to_vec()),
        software_attr(),
    ];
    let payload = try_encode_with_integrity(REFRESH_SUCCESS, txid, attrs, Some(&auth.key)).ok()?;
    Some(Outgoing {
        socket: main_socket.clone(),
        dst: source,
        payload,
    })
}

fn create_permission(
    main_socket: &Arc<UdpSocket>,
    config: &TurnConfig,
    state: &Rc<RefCell<TurnState>>,
    message: &StunMessage,
    raw: &[u8],
    source: SocketAddr,
    now: Instant,
) -> Option<Outgoing> {
    let auth = match authenticate(config, message, raw, source, state, now) {
        Auth::Ok(auth) => auth,
        Auth::Stale(key) => {
            return challenge_stale(main_socket, config, message, source, &key);
        }
        Auth::Denied => {
            return build_unauthorized(main_socket, config, state, message, source, now);
        }
    };
    let mut guard = state.borrow_mut();
    let Some(allocation) = guard.allocations.get_mut(&source) else {
        return build_error(
            main_socket,
            source,
            message,
            CREATE_PERMISSION_ERROR,
            437,
            "Allocation Mismatch",
            Some(&auth.key),
        );
    };
    if allocation.username != auth.username {
        return build_error(
            main_socket,
            source,
            message,
            CREATE_PERMISSION_ERROR,
            441,
            "Wrong Credentials",
            Some(&auth.key),
        );
    }
    let Some(peer) = message.xor_peer_address() else {
        return build_error(
            main_socket,
            source,
            message,
            CREATE_PERMISSION_ERROR,
            400,
            "Bad Request",
            Some(&auth.key),
        );
    };
    if !config.allow_private_peers && is_private_peer(peer) {
        return build_error(
            main_socket,
            source,
            message,
            CREATE_PERMISSION_ERROR,
            403,
            "Forbidden",
            Some(&auth.key),
        );
    }
    if !allocation.allow_peer(peer, now) {
        return build_error(
            main_socket,
            source,
            message,
            CREATE_PERMISSION_ERROR,
            508,
            "Insufficient Capacity",
            Some(&auth.key),
        );
    }
    let txid = message.transaction_id;
    let attrs = vec![software_attr()];
    let payload =
        try_encode_with_integrity(CREATE_PERMISSION_SUCCESS, txid, attrs, Some(&auth.key)).ok()?;
    Some(Outgoing {
        socket: main_socket.clone(),
        dst: source,
        payload,
    })
}

fn channel_bind(
    main_socket: &Arc<UdpSocket>,
    config: &TurnConfig,
    state: &Rc<RefCell<TurnState>>,
    message: &StunMessage,
    raw: &[u8],
    source: SocketAddr,
    now: Instant,
) -> Option<Outgoing> {
    let auth = match authenticate(config, message, raw, source, state, now) {
        Auth::Ok(auth) => auth,
        Auth::Stale(key) => {
            return challenge_stale(main_socket, config, message, source, &key);
        }
        Auth::Denied => {
            return build_unauthorized(main_socket, config, state, message, source, now);
        }
    };
    let mut guard = state.borrow_mut();
    let Some(allocation) = guard.allocations.get_mut(&source) else {
        return build_error(
            main_socket,
            source,
            message,
            CHANNEL_BIND_ERROR,
            437,
            "Allocation Mismatch",
            Some(&auth.key),
        );
    };
    if allocation.username != auth.username {
        return build_error(
            main_socket,
            source,
            message,
            CHANNEL_BIND_ERROR,
            441,
            "Wrong Credentials",
            Some(&auth.key),
        );
    }
    let (Some(peer), Some(channel)) = (message.xor_peer_address(), message.channel_number()) else {
        return build_error(
            main_socket,
            source,
            message,
            CHANNEL_BIND_ERROR,
            400,
            "Bad Request",
            Some(&auth.key),
        );
    };
    if !(CHANNEL_MIN..=CHANNEL_MAX).contains(&channel) {
        return build_error(
            main_socket,
            source,
            message,
            CHANNEL_BIND_ERROR,
            400,
            "Bad Request",
            Some(&auth.key),
        );
    }
    if !config.allow_private_peers && is_private_peer(peer) {
        return build_error(
            main_socket,
            source,
            message,
            CHANNEL_BIND_ERROR,
            403,
            "Forbidden",
            Some(&auth.key),
        );
    }
    if !allocation.bind_channel(channel, peer, now) {
        return build_error(
            main_socket,
            source,
            message,
            CHANNEL_BIND_ERROR,
            508,
            "Insufficient Capacity",
            Some(&auth.key),
        );
    }
    let txid = message.transaction_id;
    let attrs = vec![software_attr()];
    let payload =
        try_encode_with_integrity(CHANNEL_BIND_SUCCESS, txid, attrs, Some(&auth.key)).ok()?;
    Some(Outgoing {
        socket: main_socket.clone(),
        dst: source,
        payload,
    })
}

struct AuthOk {
    username: String,
    user_id: String,
    key: Vec<u8>,
}

enum Auth {
    Ok(AuthOk),
    Stale(Vec<u8>),
    Denied,
}

fn authenticate(
    config: &TurnConfig,
    message: &StunMessage,
    raw: &[u8],
    source: SocketAddr,
    state: &RefCell<TurnState>,
    instant: Instant,
) -> Auth {
    let (Some(username), Some(realm), Some(nonce)) =
        (message.username(), message.realm(), message.nonce())
    else {
        return Auth::Denied;
    };
    let now = now_unix();
    if realm != config.realm {
        return Auth::Denied;
    }
    let Some((expiry, user_id)) = username.split_once(':') else {
        return Auth::Denied;
    };
    let Ok(expiry) = expiry.parse::<u64>() else {
        return Auth::Denied;
    };
    if user_id.is_empty() {
        return Auth::Denied;
    }
    // REST expiry gates new allocations. Only the same authenticated transport
    // may renew its existing lease, and only before that lease expires.
    let renewing = matches!(
        message.typ,
        REFRESH_REQUEST | CREATE_PERMISSION_REQUEST | CHANNEL_BIND_REQUEST
    ) && state
        .borrow()
        .allocations
        .get(&source)
        .is_some_and(|a| a.username == username && instant < a.expires);
    if !rest_expiry_valid(expiry, now, config.credential_ttl_secs, renewing) {
        return Auth::Denied;
    }
    let password = rest_credential(config.secret.as_bytes(), &username);
    let key = long_term_key(&username, &config.realm, &password);
    if !verify_integrity(raw, &key) {
        return Auth::Denied;
    }
    if !verify_nonce(config.secret.as_bytes(), source.ip(), &nonce, now) {
        return if renewing {
            Auth::Stale(key.to_vec())
        } else {
            Auth::Denied
        };
    }
    Auth::Ok(AuthOk {
        user_id: user_id.to_string(),
        username,
        key: key.to_vec(),
    })
}

fn rest_expiry_valid(expiry: u64, now: u64, max_ttl_secs: u64, renewing: bool) -> bool {
    expiry <= now.saturating_add(max_ttl_secs) && (expiry > now || renewing)
}

// A long call also outlives the nonce window. RFC 8489 clients retry a
// signed 438 with the fresh nonce and the same long-term key.
fn challenge_stale(
    socket: &Arc<UdpSocket>,
    config: &TurnConfig,
    message: &StunMessage,
    source: SocketAddr,
    key: &[u8],
) -> Option<Outgoing> {
    let nonce = make_nonce(config.secret.as_bytes(), source.ip(), now_unix());
    let attrs = vec![
        error_attr(438, "Stale Nonce"),
        (ATTR_REALM, config.realm.as_bytes().to_vec()),
        (ATTR_NONCE, nonce.into_bytes()),
    ];
    let payload = try_encode_with_integrity(
        message.typ | 0x0110,
        message.transaction_id,
        attrs,
        Some(key),
    )
    .ok()?;
    Some(Outgoing {
        socket: socket.clone(),
        dst: source,
        payload,
    })
}

fn build_unauthorized(
    main_socket: &Arc<UdpSocket>,
    config: &TurnConfig,
    state: &Rc<RefCell<TurnState>>,
    message: &StunMessage,
    source: SocketAddr,
    now: Instant,
) -> Option<Outgoing> {
    if !state.borrow_mut().rate_limiter.allow(source.ip(), now) {
        return None;
    }
    let nonce = make_nonce(config.secret.as_bytes(), source.ip(), now_unix());
    // STUN class bits: 0b11 (error response) flips both the bit-4 and the
    // bit-8 class bit on top of the method, i.e. request | 0x0110.
    let typ = message.typ | 0x0110;
    let attrs = vec![
        error_attr(401, "Unauthorized"),
        (ATTR_REALM, config.realm.as_bytes().to_vec()),
        (ATTR_NONCE, nonce.into_bytes()),
        software_attr(),
    ];
    let payload = build(typ, message.transaction_id, attrs)
        .try_encode()
        .ok()?;
    Some(Outgoing {
        socket: main_socket.clone(),
        dst: source,
        payload,
    })
}

fn build_error(
    main_socket: &Arc<UdpSocket>,
    source: SocketAddr,
    message: &StunMessage,
    typ: u16,
    code: u16,
    reason: &str,
    key: Option<&[u8]>,
) -> Option<Outgoing> {
    let attrs = vec![error_attr(code, reason), software_attr()];
    let payload = try_encode_with_integrity(typ, message.transaction_id, attrs, key).ok()?;
    Some(Outgoing {
        socket: main_socket.clone(),
        dst: source,
        payload,
    })
}

fn bind_relay(
    config: &TurnConfig,
    bind_ip: IpAddr,
    round_robin: &mut u16,
) -> Option<(StdUdpSocket, SocketAddr)> {
    let min = config.relay_port_min.max(1);
    let max = config.relay_port_max.max(min);
    let count = u32::from(max) - u32::from(min) + 1;
    let start = u32::from(*round_robin) % count;
    for offset in 0..count {
        let port = min + ((start + offset) % count) as u16;
        let addr = SocketAddr::new(bind_ip, port);
        if let Ok(socket) = StdUdpSocket::bind(addr) {
            socket.set_nonblocking(true).ok()?;
            *round_robin = port.wrapping_add(1);
            return socket.local_addr().ok().map(|local| (socket, local));
        }
    }
    if config.allow_private_peers {
        // Tests / single-host setups: any ephemeral port is fine.
        let socket = StdUdpSocket::bind(SocketAddr::new(bind_ip, 0)).ok()?;
        socket.set_nonblocking(true).ok()?;
        return socket.local_addr().ok().map(|local| (socket, local));
    }
    None
}

fn is_private_v4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0xC0) == 64;
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_multicast()
        || is_cgnat
        || octets[0] == 0
        || octets[0] >= 240
        || octets[..2] == [198, 18]
        || octets[..2] == [198, 19]
        || octets == [168, 63, 129, 16]
}

fn is_private_peer(addr: SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_v4(v4);
            }
            if let Some(v4) = v6.to_ipv4() {
                if is_private_v4(v4) {
                    return true;
                }
            }
            // Only native global unicast: reject NAT64/compatible forms and 6to4.
            v6.segments()[0] & 0xe000 != 0x2000
                || v6.segments()[0] == 0x2002
                || v6.segments()[..2] == [0x2001, 0]
                || v6.segments()[..2] == [0x2001, 0x0db8]
                || v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_multicast()
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_txid() -> [u8; 12] {
    let mut bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes
}

fn next_port_seed() -> u16 {
    let mut bytes = [0u8; 2];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    u16::from_be_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stun::{decode_xor_address, ATTR_REQUESTED_TRANSPORT, ATTR_USERNAME};
    use std::io::{Read, Write};
    use std::net::TcpStream as StdTcpStream;

    fn tcp_stun_exchange(stream: &mut StdTcpStream, request: &[u8]) -> StunMessage {
        stream.write_all(request).expect("write TCP STUN request");
        let mut header = [0u8; 4];
        stream
            .read_exact(&mut header)
            .expect("read STUN response header");
        let body_len = usize::from(u16::from_be_bytes([header[2], header[3]]));
        let mut response = vec![0u8; 20 + body_len];
        response[..4].copy_from_slice(&header);
        stream
            .read_exact(&mut response[4..])
            .expect("read complete STUN response");
        StunMessage::parse(&response).expect("parse TCP STUN response")
    }

    #[test]
    fn turn_config_debug_redacts_secret() {
        let cfg = TurnConfig::new(
            "127.0.0.1:3578".parse().unwrap(),
            "svyaz",
            "super-secret-turn-key",
        );
        let debug = format!("{cfg:?}");
        assert!(!debug.contains("super-secret-turn-key"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn tcp_channel_data_is_padded_to_four_byte_boundary() {
        let frame = tcp_frame(&[0x40, 0x01, 0x00, 0x01, 0xaa]);
        assert_eq!(frame, [0x40, 0x01, 0x00, 0x01, 0xaa, 0x00, 0x00, 0x00]);
    }

    #[test]
    fn tcp_ingress_binds_loopback_and_points_at_udp_relay() {
        let udp = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let tcp = TurnTcpServer::prepare("127.0.0.1:0".parse().unwrap(), udp.local_addr().unwrap())
            .unwrap();
        assert!(tcp.local_addr().ip().is_loopback());
        assert_eq!(tcp.target, udp.local_addr().unwrap());
    }

    #[test]
    fn tcp_ingress_normalizes_wildcard_target_to_loopback() {
        let tcp = TurnTcpServer::prepare(
            "127.0.0.1:0".parse().unwrap(),
            "0.0.0.0:3578".parse().unwrap(),
        )
        .unwrap();
        assert_eq!(tcp.target, "127.0.0.1:3578".parse().unwrap());
    }

    #[test]
    fn tcp_listener_bridges_a_real_stun_binding_exchange() {
        let mut config =
            TurnConfig::new("127.0.0.1:0".parse().unwrap(), "svyaz", "tcp-test-secret");
        config.allow_private_peers = true;
        let udp = TurnServer::prepare(config).unwrap();
        let tcp = TurnTcpServer::prepare("127.0.0.1:0".parse().unwrap(), udp.local_addr()).unwrap();
        udp.spawn();
        tcp.spawn();

        let mut client =
            StdTcpStream::connect(tcp.local_addr()).expect("connect TCP TURN listener");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let response = tcp_stun_exchange(
            &mut client,
            &build(BINDING_REQUEST, [0x61; 12], Vec::new()).encode(),
        );
        assert_eq!(response.typ, BINDING_SUCCESS);
        assert_eq!(response.transaction_id, [0x61; 12]);
    }

    #[test]
    fn disconnect_after_allocate_keeps_udp_tuple_reserved_until_expiry() {
        let mut config =
            TurnConfig::new("127.0.0.1:0".parse().unwrap(), "svyaz", "tcp-test-secret");
        config.allow_private_peers = true;
        let udp = TurnServer::prepare(config).unwrap();
        let tcp = TurnTcpServer::prepare("127.0.0.1:0".parse().unwrap(), udp.local_addr()).unwrap();
        udp.spawn();
        tcp.spawn();

        let mut first = StdTcpStream::connect(tcp.local_addr()).unwrap();
        first
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let binding_before = tcp_stun_exchange(
            &mut first,
            &build(BINDING_REQUEST, [0x62; 12], Vec::new()).encode(),
        );
        let mapped_before = decode_xor_address(
            binding_before.attr(ATTR_XOR_MAPPED_ADDRESS).unwrap(),
            &binding_before.transaction_id,
        )
        .unwrap();

        let challenge = tcp_stun_exchange(
            &mut first,
            &build(
                ALLOCATE_REQUEST,
                [0x63; 12],
                vec![(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0])],
            )
            .encode(),
        );
        assert_eq!(challenge.error_code().unwrap().0, 401);
        let username = format!("{}:tcp-user", now_unix() + 600);
        let password = rest_credential(b"tcp-test-secret", &username);
        let key = long_term_key(&username, "svyaz", &password);
        let authenticated_allocate = try_encode_with_integrity(
            ALLOCATE_REQUEST,
            [0x64; 12],
            vec![
                (ATTR_USERNAME, username.into_bytes()),
                (ATTR_REALM, b"svyaz".to_vec()),
                (ATTR_NONCE, challenge.nonce().unwrap().into_bytes()),
                (ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]),
            ],
            Some(&key),
        )
        .unwrap();
        assert_eq!(
            tcp_stun_exchange(&mut first, &authenticated_allocate).typ,
            ALLOCATE_SUCCESS
        );
        drop(first);

        // Let the bridge observe EOF and transfer the permit to the quarantine.
        std::thread::sleep(Duration::from_millis(50));
        let mut second = StdTcpStream::connect(tcp.local_addr()).unwrap();
        second
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let binding_after = tcp_stun_exchange(
            &mut second,
            &build(BINDING_REQUEST, [0x65; 12], Vec::new()).encode(),
        );
        let mapped_after = decode_xor_address(
            binding_after.attr(ATTR_XOR_MAPPED_ADDRESS).unwrap(),
            &binding_after.transaction_id,
        )
        .unwrap();
        assert_ne!(
            mapped_before, mapped_after,
            "live allocation 5-tuple was reused"
        );
    }

    #[test]
    fn rest_hmac_expiry_is_bounded_by_configured_ttl() {
        let now = 1_700_000_000;
        assert!(rest_expiry_valid(now + 600, now, 600, false));
        assert!(!rest_expiry_valid(now, now, 600, false));
        assert!(!rest_expiry_valid(now + 601, now, 600, false));
        assert!(rest_expiry_valid(now - 1, now, 600, true));
        assert!(!rest_expiry_valid(now + 601, now, 600, true));
    }

    #[test]
    fn stateless_nonce_validates_window_and_source_ip() {
        let secret = b"turn-secret";
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let other_ip: IpAddr = "203.0.113.11".parse().unwrap();
        let t0 = 1_700_000_000;
        let nonce = make_nonce(secret, ip, t0);

        assert!(verify_nonce(secret, ip, &nonce, t0));
        assert!(verify_nonce(secret, ip, &nonce, t0 + 599));
        assert!(verify_nonce(secret, ip, &nonce, t0 - 599));
        assert!(!verify_nonce(secret, ip, &nonce, t0 + 700));
        assert!(!verify_nonce(secret, ip, &nonce, t0 - 700));
        assert!(!verify_nonce(secret, other_ip, &nonce, t0));
        assert!(!verify_nonce(b"wrong-secret", ip, &nonce, t0));
    }

    #[test]
    fn private_peer_blocks_v4_mapped_v6_cgnat_and_multicast() {
        for blocked in [
            "127.0.0.1:1234",
            "10.0.0.1:1234",
            "100.64.0.1:1234",
            "100.127.255.254:1234",
            "224.0.0.1:1234",
            "[::1]:1234",
            "[::ffff:127.0.0.1]:1234",
            "[::ffff:10.0.0.1]:1234",
            "[::ffff:100.64.1.1]:1234",
            "[ff02::1]:1234",
        ] {
            let addr: SocketAddr = blocked.parse().unwrap();
            assert!(is_private_peer(addr), "expected {addr} to be blocked");
        }
        for allowed in [
            "8.8.8.8:1234",
            "100.128.0.1:1234",
            "[2606:4700:4700::1111]:1234",
        ] {
            let addr: SocketAddr = allowed.parse().unwrap();
            assert!(!is_private_peer(addr), "expected {addr} to be allowed");
        }
    }

    #[test]
    fn peer_acl_metadata_covers_special_ipv4_ipv6_and_nat64_ranges() {
        for denied in [
            "192.0.2.1:3478",                                 // documentation
            "198.18.0.1:3478",                                // benchmarking
            "[2001:db8::1]:3478",                             // documentation
            "[64:ff9b::8.8.8.8]:3478",                        // well-known NAT64
            "[64:ff9b:1::808:808]:3478",                      // local-use NAT64
            "[2002:0808:0808::1]:3478",                       // 6to4
            "[2001:0000:4136:e378:8000:63bf:3fff:fdd2]:3478", // Teredo
        ] {
            let addr: SocketAddr = denied.parse().unwrap();
            assert!(
                is_private_peer(addr),
                "expected special-use {addr} to be denied"
            );
        }
        for allowed in ["8.8.8.8:3478", "[2606:4700:4700::1111]:3478"] {
            let addr: SocketAddr = allowed.parse().unwrap();
            assert!(
                !is_private_peer(addr),
                "expected global unicast {addr} to be allowed"
            );
        }
    }

    #[test]
    fn rate_limiter_bounds_memory_and_caps_burst() {
        let mut limiter = UnauthRateLimiter::new(2, 3.0, 1.0);
        let now = Instant::now();
        let ip1: IpAddr = "198.51.100.1".parse().unwrap();
        let ip2: IpAddr = "198.51.100.2".parse().unwrap();
        let ip3: IpAddr = "198.51.100.3".parse().unwrap();

        assert!(limiter.allow(ip1, now));
        assert!(limiter.allow(ip1, now));
        assert!(limiter.allow(ip1, now));
        assert!(!limiter.allow(ip1, now));

        assert!(limiter.allow(ip2, now));
        // Table is at capacity (2) with active entries -> third IP denied, no growth.
        assert!(!limiter.allow(ip3, now));
        assert_eq!(limiter.buckets.len(), 2);

        // After stale timeout, old entries are pruned and ip3 is admitted.
        let later = now + RATE_LIMIT_STALE_AFTER + Duration::from_secs(1);
        assert!(limiter.allow(ip3, later));
        assert_eq!(limiter.buckets.len(), 1);
    }
}
