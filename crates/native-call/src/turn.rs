//! Compact STUN/TURN client over plain UDP.
//!
//! This is the outbound half of the embedded relay in `messeger-media-sfu`: it
//! speaks the same wire subset (RFC 8489 header, XOR addresses, HMAC-SHA1
//! `MESSAGE-INTEGRITY`) but shares no code with the server, so the native call
//! plane can talk to any TURN server that supports Allocate,
//! CreatePermission, Refresh and Send/Data indications.
//!
//! Only [`std::net::UdpSocket`] and the pure-Rust `hmac`/`sha1`/`md-5` crates
//! are used: no TLS (so `turns:` URLs are rejected) and no TCP framing.

use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use rand::rngs::OsRng;
use rand::RngCore;
use sha1::Sha1;
use thiserror::Error;
use zeroize::Zeroize;

const MAGIC_COOKIE: u32 = 0x2112_a442;
const HEADER_LEN: usize = 20;
/// UDP port used when a TURN URL does not spell one out. Matches the built-in
/// relay default so a node's advertised URLs stay self-consistent.
const DEFAULT_PORT: u16 = 3578;
const DEFAULT_LIFETIME: u32 = 600;
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_DATAGRAM: usize = 65_535;

const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;

const ALLOCATE_REQUEST: u16 = 0x0003;
const ALLOCATE_SUCCESS: u16 = 0x0103;

const REFRESH_REQUEST: u16 = 0x0004;
const REFRESH_SUCCESS: u16 = 0x0104;

const CREATE_PERMISSION_REQUEST: u16 = 0x0008;
const CREATE_PERMISSION_SUCCESS: u16 = 0x0108;

const SEND_INDICATION: u16 = 0x0016;
const DATA_INDICATION: u16 = 0x0017;

const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_ERROR_CODE: u16 = 0x0009;
const ATTR_USERNAME: u16 = 0x0006;
const ATTR_LIFETIME: u16 = 0x000d;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// One ICE server entry, shaped like the browser `RTCIceServer` object.
#[derive(Clone, Default)]
pub struct IceServerConfig {
    /// `stun:`/`turn:` URLs, tried in order until one parses.
    pub urls: Vec<String>,
    /// TURN REST username (`<unix_expiry>:<user_id>` for the embedded relay).
    pub username: Option<String>,
    /// TURN REST credential (the base64 HMAC-SHA1 password).
    pub credential: Option<String>,
}

impl std::fmt::Debug for IceServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IceServerConfig")
            .field("urls", &self.urls)
            .field("username", &self.username)
            // The TURN REST credential is a bearer secret; never print it.
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl IceServerConfig {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            urls: vec![url.into()],
            username: None,
            credential: None,
        }
    }

    /// A reflexive-only (`stun:`) server: useful for [`StunTurnClient::binding`].
    pub fn stun(url: impl Into<String>) -> Self {
        Self::new(url)
    }

    /// A relaying (`turn:`) server with long-term credentials.
    pub fn turn(
        url: impl Into<String>,
        username: impl Into<String>,
        credential: impl Into<String>,
    ) -> Self {
        Self {
            urls: vec![url.into()],
            username: Some(username.into()),
            credential: Some(credential.into()),
        }
    }
}

/// Result of a successful `Allocate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnAllocation {
    /// Relay transport address peers send to.
    pub relayed: SocketAddr,
    /// Reflexive address of the client, when the server reports one.
    pub mapped: Option<SocketAddr>,
    /// Granted allocation lifetime in seconds.
    pub lifetime: u32,
}

#[derive(Debug, Error)]
pub enum TurnError {
    #[error("invalid ICE server url: {0}")]
    InvalidUrl(String),
    #[error("unsupported ICE server scheme: {0}")]
    UnsupportedScheme(String),
    #[error("only UDP TURN transport is supported, got: {0}")]
    UnsupportedTransport(String),
    #[error("a turn username and credential are required for this request")]
    MissingCredentials,
    #[error("stun/turn io error: {0}")]
    Io(#[from] io::Error),
    #[error("timed out waiting for a stun/turn response")]
    Timeout,
    #[error("malformed stun message: {0}")]
    Malformed(&'static str),
    #[error("stun/turn server error {code}: {reason}")]
    Server { code: u16, reason: String },
    #[error("unexpected stun message type {0:#06x}")]
    UnexpectedType(u16),
}

/// A single connected UDP socket speaking STUN/TURN to one server.
pub struct StunTurnClient {
    socket: UdpSocket,
    server: SocketAddr,
    username: Option<String>,
    credential: Option<String>,
    realm: Option<String>,
    nonce: Option<String>,
    key: Option<[u8; 16]>,
    pending: VecDeque<(SocketAddr, Vec<u8>)>,
}

impl std::fmt::Debug for StunTurnClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StunTurnClient")
            .field("socket", &self.socket)
            .field("server", &self.server)
            .field("username", &self.username)
            // Credentials and the derived MD5 key are secrets.
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "<redacted>"),
            )
            .field("realm", &self.realm)
            .field("nonce", &self.nonce)
            .field("key", &self.key.as_ref().map(|_| "<redacted>"))
            .field("pending", &self.pending.len())
            .finish()
    }
}

impl Drop for StunTurnClient {
    fn drop(&mut self) {
        if let Some(key) = self.key.as_mut() {
            key.zeroize();
        }
        if let Some(credential) = self.credential.as_mut() {
            credential.zeroize();
        }
    }
}

impl StunTurnClient {
    /// Bind an ephemeral socket and connect it to the first parsable URL.
    pub fn connect(config: &IceServerConfig) -> Result<Self, TurnError> {
        let mut failure = None;
        for url in &config.urls {
            let server = match resolve_url(url) {
                Ok(server) => server,
                Err(err) => {
                    failure = Some(err);
                    continue;
                }
            };
            let bind: SocketAddr = if server.is_ipv4() {
                (Ipv4Addr::UNSPECIFIED, 0).into()
            } else {
                (Ipv6Addr::UNSPECIFIED, 0).into()
            };
            let socket = UdpSocket::bind(bind)?;
            socket.connect(server)?;
            socket.set_read_timeout(Some(READ_TIMEOUT))?;
            return Ok(Self {
                socket,
                server,
                username: config.username.clone(),
                credential: config.credential.clone(),
                realm: None,
                nonce: None,
                key: None,
                pending: VecDeque::new(),
            });
        }
        Err(failure
            .unwrap_or_else(|| TurnError::InvalidUrl("no ICE servers configured".to_owned())))
    }

    /// Server the socket is connected to.
    pub fn server_addr(&self) -> SocketAddr {
        self.server
    }

    /// STUN Binding: the reflexive address the server sees for this socket.
    pub fn binding(&mut self) -> Result<SocketAddr, TurnError> {
        let txid = Self::next_txid();
        let raw = encode(BINDING_REQUEST, txid, &[]);
        let message = self.exchange(BINDING_SUCCESS, txid, &raw)?;
        let value = message
            .attr(ATTR_XOR_MAPPED_ADDRESS)
            .ok_or(TurnError::Malformed(
                "binding response has no XOR-MAPPED-ADDRESS",
            ))?;
        decode_xor_address(value, &message.txid)
            .ok_or(TurnError::Malformed("XOR-MAPPED-ADDRESS is malformed"))
    }

    /// Allocate a relay: unauthenticated request, 401 `REALM`/`NONCE`, then a
    /// signed `Allocate` with the long-term credential key.
    pub fn allocate(&mut self) -> Result<TurnAllocation, TurnError> {
        let txid = Self::next_txid();
        let raw = encode(
            ALLOCATE_REQUEST,
            txid,
            &[(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0])],
        );
        let challenge = self.request(txid, &raw)?;
        if challenge.typ == ALLOCATE_SUCCESS {
            return allocation_from(&challenge);
        }
        let (code, reason) = challenge
            .error_code()
            .ok_or(TurnError::Malformed("allocate response has no ERROR-CODE"))?;
        if code != 401 {
            return Err(TurnError::Server { code, reason });
        }
        let (Some(realm), Some(nonce)) = (challenge.realm(), challenge.nonce()) else {
            return Err(TurnError::Malformed(
                "401 challenge is missing REALM or NONCE",
            ));
        };
        let username = self.username.clone().ok_or(TurnError::MissingCredentials)?;
        let credential = self
            .credential
            .clone()
            .ok_or(TurnError::MissingCredentials)?;
        self.key = Some(long_term_key(&username, &realm, &credential));
        self.realm = Some(realm);
        self.nonce = Some(nonce);

        let txid = Self::next_txid();
        let raw = self.authed(
            ALLOCATE_REQUEST,
            txid,
            vec![
                (ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]),
                (ATTR_LIFETIME, DEFAULT_LIFETIME.to_be_bytes().to_vec()),
            ],
        )?;
        let message = self.exchange(ALLOCATE_SUCCESS, txid, &raw)?;
        allocation_from(&message)
    }

    /// Install (or refresh) a permission for the peer's IP address.
    pub fn create_permission(&mut self, peer: SocketAddr) -> Result<(), TurnError> {
        let txid = Self::next_txid();
        let raw = self.authed(
            CREATE_PERMISSION_REQUEST,
            txid,
            vec![xor_address(ATTR_XOR_PEER_ADDRESS, peer, &txid)],
        )?;
        self.exchange(CREATE_PERMISSION_SUCCESS, txid, &raw)?;
        Ok(())
    }

    /// Refresh the allocation; `0` releases it. Returns the granted lifetime.
    pub fn refresh(&mut self, lifetime_secs: u32) -> Result<u32, TurnError> {
        let txid = Self::next_txid();
        let raw = self.authed(
            REFRESH_REQUEST,
            txid,
            vec![(ATTR_LIFETIME, lifetime_secs.to_be_bytes().to_vec())],
        )?;
        let message = self.exchange(REFRESH_SUCCESS, txid, &raw)?;
        Ok(message.lifetime().unwrap_or(0))
    }

    /// Relay a datagram to the peer through a `Send` indication.
    pub fn send_data(&mut self, peer: SocketAddr, payload: &[u8]) -> Result<(), TurnError> {
        let txid = Self::next_txid();
        let attrs = vec![
            xor_address(ATTR_XOR_PEER_ADDRESS, peer, &txid),
            (ATTR_DATA, payload.to_vec()),
        ];
        let raw = encode(SEND_INDICATION, txid, &attrs);
        self.send_raw(&raw)
    }

    /// Next datagram relayed from a peer, delivered as a `Data` indication.
    pub fn recv_data(&mut self) -> Result<(SocketAddr, Vec<u8>), TurnError> {
        if let Some(datagram) = self.pending.pop_front() {
            return Ok(datagram);
        }
        // `request` may have left a tiny deadline-derived timeout behind.
        self.socket.set_read_timeout(Some(READ_TIMEOUT))?;
        loop {
            let message = self.read_message()?;
            if message.typ != DATA_INDICATION {
                continue;
            }
            let peer = message
                .attr(ATTR_XOR_PEER_ADDRESS)
                .and_then(|value| decode_xor_address(value, &message.txid))
                .ok_or(TurnError::Malformed(
                    "data indication has no XOR-PEER-ADDRESS",
                ))?;
            let data = message
                .attr(ATTR_DATA)
                .ok_or(TurnError::Malformed("data indication has no DATA"))?
                .to_vec();
            return Ok((peer, data));
        }
    }

    fn next_txid() -> [u8; 12] {
        random_txid()
    }

    fn send_raw(&mut self, raw: &[u8]) -> Result<(), TurnError> {
        match self.socket.send_to(raw, self.server) {
            Ok(_) => Ok(()),
            Err(err) => Err(map_io(err)),
        }
    }

    fn read_message(&mut self) -> Result<Message, TurnError> {
        let mut buf = vec![0u8; MAX_DATAGRAM];
        let len = self.socket.recv(&mut buf).map_err(map_io)?;
        Message::parse(&buf[..len])
    }

    /// Send a request and wait for the response with the matching transaction.
    /// Data indications that arrive meanwhile are queued for [`Self::recv_data`].
    fn request(&mut self, txid: [u8; 12], raw: &[u8]) -> Result<Message, TurnError> {
        self.send_raw(raw)?;
        // One wall-clock deadline for the whole exchange: a peer that keeps
        // sending DATA-INDICATION must not be able to extend the wait forever
        // by resetting the per-read timeout.
        let deadline = Instant::now() + READ_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TurnError::Timeout);
            }
            self.socket
                .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))?;
            let message = self.read_message()?;
            if message.typ == DATA_INDICATION {
                self.queue_data(message);
                continue;
            }
            if message.txid == txid {
                return Ok(message);
            }
        }
    }

    fn exchange(
        &mut self,
        expected: u16,
        txid: [u8; 12],
        raw: &[u8],
    ) -> Result<Message, TurnError> {
        let message = self.request(txid, raw)?;
        if message.typ == expected {
            return Ok(message);
        }
        if is_error(message.typ) {
            let (code, reason) = message.error_code().unwrap_or((0, String::new()));
            return Err(TurnError::Server { code, reason });
        }
        Err(TurnError::UnexpectedType(message.typ))
    }

    fn queue_data(&mut self, message: Message) {
        let peer = message
            .attr(ATTR_XOR_PEER_ADDRESS)
            .and_then(|value| decode_xor_address(value, &message.txid));
        let Some(data) = message.attr(ATTR_DATA) else {
            return;
        };
        if let Some(peer) = peer {
            self.pending.push_back((peer, data.to_vec()));
        }
    }

    fn authed(
        &self,
        typ: u16,
        txid: [u8; 12],
        extra: Vec<(u16, Vec<u8>)>,
    ) -> Result<Vec<u8>, TurnError> {
        let key = self.key.ok_or(TurnError::MissingCredentials)?;
        let mut attrs = self.auth_attrs()?;
        attrs.extend(extra);
        Ok(encode_with_integrity(typ, txid, &attrs, &key))
    }

    fn auth_attrs(&self) -> Result<Vec<(u16, Vec<u8>)>, TurnError> {
        let username = self
            .username
            .as_deref()
            .ok_or(TurnError::MissingCredentials)?;
        let realm = self
            .realm
            .as_deref()
            .ok_or(TurnError::Malformed("server did not send a REALM"))?;
        let nonce = self
            .nonce
            .as_deref()
            .ok_or(TurnError::Malformed("server did not send a NONCE"))?;
        Ok(vec![
            (ATTR_USERNAME, username.as_bytes().to_vec()),
            (ATTR_REALM, realm.as_bytes().to_vec()),
            (ATTR_NONCE, nonce.as_bytes().to_vec()),
        ])
    }
}

#[derive(Debug)]
struct Message {
    typ: u16,
    txid: [u8; 12],
    attrs: Vec<(u16, Vec<u8>)>,
}

impl Message {
    fn parse(buf: &[u8]) -> Result<Self, TurnError> {
        if buf.len() < HEADER_LEN {
            return Err(TurnError::Malformed("message shorter than the stun header"));
        }
        let typ = u16::from_be_bytes([buf[0], buf[1]]);
        let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        if buf.len() < HEADER_LEN + len {
            return Err(TurnError::Malformed("truncated stun message"));
        }
        if u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) != MAGIC_COOKIE {
            return Err(TurnError::Malformed("wrong stun magic cookie"));
        }
        let mut txid = [0u8; 12];
        txid.copy_from_slice(&buf[8..20]);

        let mut attrs = Vec::new();
        let end = HEADER_LEN + len;
        let mut pos = HEADER_LEN;
        while pos + 4 <= end {
            let at = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
            let al = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
            let start = pos + 4;
            let stop = start + al;
            if stop > end {
                return Err(TurnError::Malformed("stun attribute overruns the message"));
            }
            attrs.push((at, buf[start..stop].to_vec()));
            pos = start + ((al + 3) & !3);
        }

        Ok(Self { typ, txid, attrs })
    }

    fn attr(&self, wanted: u16) -> Option<&[u8]> {
        self.attrs
            .iter()
            .find(|(typ, _)| *typ == wanted)
            .map(|(_, value)| value.as_slice())
    }

    fn lifetime(&self) -> Option<u32> {
        self.attr(ATTR_LIFETIME)
            .filter(|value| value.len() >= 4)
            .map(|value| u32::from_be_bytes([value[0], value[1], value[2], value[3]]))
    }

    fn realm(&self) -> Option<String> {
        self.attr(ATTR_REALM)
            .and_then(|value| std::str::from_utf8(value).ok())
            .map(str::to_owned)
    }

    fn nonce(&self) -> Option<String> {
        self.attr(ATTR_NONCE)
            .and_then(|value| std::str::from_utf8(value).ok())
            .map(str::to_owned)
    }

    fn error_code(&self) -> Option<(u16, String)> {
        let value = self.attr(ATTR_ERROR_CODE)?;
        if value.len() < 4 {
            return None;
        }
        let class = u16::from(value[2] & 0x07);
        let number = u16::from(value[3]);
        let reason = String::from_utf8_lossy(&value[4..]).into_owned();
        Some((class * 100 + number, reason))
    }
}

fn allocation_from(message: &Message) -> Result<TurnAllocation, TurnError> {
    let relayed = message
        .attr(ATTR_XOR_RELAYED_ADDRESS)
        .and_then(|value| decode_xor_address(value, &message.txid))
        .ok_or(TurnError::Malformed(
            "allocate response has no XOR-RELAYED-ADDRESS",
        ))?;
    let mapped = message
        .attr(ATTR_XOR_MAPPED_ADDRESS)
        .and_then(|value| decode_xor_address(value, &message.txid));
    Ok(TurnAllocation {
        relayed,
        mapped,
        lifetime: message.lifetime().unwrap_or(0),
    })
}

fn is_error(typ: u16) -> bool {
    typ & 0x0110 == 0x0110
}

/// STUN Binding over an existing (non-blocking) UDP socket.
///
/// The call session owns the media socket, so the reflexive address must be
/// measured for that exact socket and not for a temporary probe socket.
/// `cancelled` is polled while waiting, which lets `NativeCallSession::stop`
/// interrupt a call setup that is stuck on an unreachable STUN server.
pub fn stun_binding(
    socket: &UdpSocket,
    server: SocketAddr,
    cancelled: impl Fn() -> bool,
) -> Result<SocketAddr, TurnError> {
    let txid = random_txid();
    let raw = encode(BINDING_REQUEST, txid, &[]);
    socket.send_to(&raw, server).map_err(map_io)?;

    let deadline = Instant::now() + READ_TIMEOUT;
    let mut buf = vec![0u8; MAX_DATAGRAM];
    loop {
        if cancelled() {
            return Err(TurnError::Timeout);
        }
        match socket.recv_from(&mut buf) {
            Ok((len, source)) if source == server => {
                let message = Message::parse(&buf[..len])?;
                if message.txid != txid || message.typ != BINDING_SUCCESS {
                    continue;
                }
                let value = message
                    .attr(ATTR_XOR_MAPPED_ADDRESS)
                    .ok_or(TurnError::Malformed(
                        "binding response has no XOR-MAPPED-ADDRESS",
                    ))?;
                return decode_xor_address(value, &message.txid)
                    .ok_or(TurnError::Malformed("XOR-MAPPED-ADDRESS is malformed"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(TurnError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => return Err(map_io(err)),
        }
    }
}

fn random_txid() -> [u8; 12] {
    let mut txid = [0u8; 12];
    OsRng.fill_bytes(&mut txid);
    txid
}

fn encode(typ: u16, txid: [u8; 12], attrs: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let attrs_len: usize = attrs
        .iter()
        .map(|(_, value)| 4 + ((value.len() + 3) & !3))
        .sum();
    let mut out = Vec::with_capacity(HEADER_LEN + attrs_len);
    out.extend_from_slice(&typ.to_be_bytes());
    out.extend_from_slice(&(attrs_len as u16).to_be_bytes());
    out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out.extend_from_slice(&txid);
    push_attrs(&mut out, attrs);
    out
}

/// Encode with a trailing `MESSAGE-INTEGRITY`: the HMAC covers the message
/// whose header length already accounts for the 24-byte attribute.
fn encode_with_integrity(
    typ: u16,
    txid: [u8; 12],
    attrs: &[(u16, Vec<u8>)],
    key: &[u8; 16],
) -> Vec<u8> {
    let attrs_len: usize = attrs
        .iter()
        .map(|(_, value)| 4 + ((value.len() + 3) & !3))
        .sum();
    let mut out = Vec::with_capacity(HEADER_LEN + attrs_len + 24);
    out.extend_from_slice(&typ.to_be_bytes());
    out.extend_from_slice(&((attrs_len + 24) as u16).to_be_bytes());
    out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out.extend_from_slice(&txid);
    push_attrs(&mut out, attrs);

    let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(&out);
    let digest = mac.finalize().into_bytes();
    out.extend_from_slice(&ATTR_MESSAGE_INTEGRITY.to_be_bytes());
    out.extend_from_slice(&20u16.to_be_bytes());
    out.extend_from_slice(&digest);
    out
}

fn push_attrs(out: &mut Vec<u8>, attrs: &[(u16, Vec<u8>)]) {
    for (typ, value) in attrs {
        out.extend_from_slice(&typ.to_be_bytes());
        out.extend_from_slice(&(value.len() as u16).to_be_bytes());
        out.extend_from_slice(value);
        let pad = (4 - (value.len() % 4)) % 4;
        out.resize(out.len() + pad, 0);
    }
}

fn xor_address(attr_type: u16, addr: SocketAddr, txid: &[u8; 12]) -> (u16, Vec<u8>) {
    let mut value = Vec::with_capacity(20);
    value.push(0);
    match addr {
        SocketAddr::V4(v4) => {
            value.push(0x01);
            value.extend_from_slice(&(v4.port() ^ 0x2112).to_be_bytes());
            let ip = u32::from(*v4.ip()) ^ MAGIC_COOKIE;
            value.extend_from_slice(&ip.to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            value.push(0x02);
            value.extend_from_slice(&(v6.port() ^ 0x2112).to_be_bytes());
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(txid);
            for (index, byte) in v6.ip().octets().iter().enumerate() {
                value.push(byte ^ mask[index]);
            }
        }
    }
    (attr_type, value)
}

fn decode_xor_address(value: &[u8], txid: &[u8; 12]) -> Option<SocketAddr> {
    if value.len() < 4 {
        return None;
    }
    let family = value[1];
    let port = u16::from_be_bytes([value[2], value[3]]) ^ 0x2112;
    match family {
        0x01 => {
            if value.len() < 8 {
                return None;
            }
            let ip = u32::from_be_bytes([value[4], value[5], value[6], value[7]]) ^ MAGIC_COOKIE;
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port))
        }
        0x02 => {
            if value.len() < 20 {
                return None;
            }
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(txid);
            let mut octets = [0u8; 16];
            for (index, byte) in octets.iter_mut().enumerate() {
                *byte = value[4 + index] ^ mask[index];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

/// Long-term credential key: `MD5(username:realm:password)`.
fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(username.as_bytes());
    hasher.update(b":");
    hasher.update(realm.as_bytes());
    hasher.update(b":");
    hasher.update(password.as_bytes());
    hasher.finalize().into()
}

fn map_io(err: io::Error) -> TurnError {
    match err.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => TurnError::Timeout,
        _ => TurnError::Io(err),
    }
}

/// Resolve an ICE server URL (`stun:host:port`, `turn:host:port?...`) to a
/// socket address. Exposed for the call session's real-socket STUN probe.
pub fn resolve_server_url(url: &str) -> Result<SocketAddr, TurnError> {
    resolve_url(url)
}

/// Parse `stun:host:port`, `turn:host:port?transport=udp` (and the same
/// without an explicit port, which defaults to 3578).
fn resolve_url(url: &str) -> Result<SocketAddr, TurnError> {
    let (scheme, rest) = url
        .split_once(':')
        .ok_or_else(|| TurnError::InvalidUrl(url.to_owned()))?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "stun" && scheme != "turn" {
        return Err(TurnError::UnsupportedScheme(scheme));
    }
    let (host_port, query) = match rest.split_once('?') {
        Some((host_port, query)) => (host_port, Some(query)),
        None => (rest, None),
    };
    if let Some(query) = query {
        for pair in query.split('&') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            if key.eq_ignore_ascii_case("transport") && !value.eq_ignore_ascii_case("udp") {
                return Err(TurnError::UnsupportedTransport(value.to_owned()));
            }
        }
    }
    let host_port = host_port.trim_start_matches("//");
    if host_port.is_empty() {
        return Err(TurnError::InvalidUrl(url.to_owned()));
    }
    let (host, port) = split_host_port(host_port)?;
    (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| TurnError::InvalidUrl(url.to_owned()))?
        .next()
        .ok_or_else(|| TurnError::InvalidUrl(url.to_owned()))
}

fn split_host_port(host_port: &str) -> Result<(String, u16), TurnError> {
    if let Some(rest) = host_port.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| TurnError::InvalidUrl(host_port.to_owned()))?;
        let port = match tail.strip_prefix(':') {
            Some(port) if !port.is_empty() => port
                .parse()
                .map_err(|_| TurnError::InvalidUrl(host_port.to_owned()))?,
            _ => DEFAULT_PORT,
        };
        return Ok((host.to_owned(), port));
    }
    match host_port.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !port.is_empty() => Ok((
            host.to_owned(),
            port.parse()
                .map_err(|_| TurnError::InvalidUrl(host_port.to_owned()))?,
        )),
        Some(_) => Err(TurnError::InvalidUrl(host_port.to_owned())),
        None => Ok((host_port.to_owned(), DEFAULT_PORT)),
    }
}
