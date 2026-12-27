//! Embedded media services for group calls.
//!
//! Two independent pieces live here:
//!
//! * [`turn`] — a small STUN/TURN relay (RFC 5389 / RFC 5766) so a client behind
//!   a symmetric NAT can still reach the SFU. It is pure Rust (RustCrypto
//!   HMAC-SHA1 + MD5) and does not depend on `str0m`.
//! * [`sfu`] — a `str0m` based selective forwarding unit. Every participant
//!   device is one `Rtc` peer; the media of each peer is forwarded to all other
//!   devices of the same group chat.
//!
//! Both listeners bind synchronously in [`MediaServer::prepare`] (so a `:0`
//! bind resolves the real port before anything is advertised) and are moved to
//! their blocking threads by [`MediaServer::spawn`]. Keeping the sockets out of
//! the async runtime matters: `str0m` is a synchronous, poll-driven stack.
//!
//! A listener that cannot bind is disabled on its own (a warning is logged)
//! instead of taking the other one — or the whole relay — down with it.

pub mod sfu;
pub mod stun;
pub mod turn;

pub use sfu::{AllowAllAccess, RoomAccess, SfuConfig, SfuEvent, SfuHandle};
pub use turn::{TurnConfig, TurnServer};

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use tokio::sync::mpsc::Sender;
use tracing::{info, warn};

/// TURN + SFU bound sockets, ready to be handed to their worker threads.
///
/// Either half may be absent: TURN is opt-in (`TURN_ENABLED`) and the SFU can
/// be switched off by clearing `SFU_BIND_ADDR`.
pub struct MediaServer {
    turn: Option<TurnServer>,
    turn_tcp: Option<turn::TurnTcpServer>,
    sfu: Option<SfuHandle>,
}

impl std::fmt::Debug for MediaServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaServer")
            .field("turn", &self.turn_addr())
            .field("sfu", &self.sfu_addr())
            .finish()
    }
}

impl MediaServer {
    /// Bind every configured UDP listener. No thread is started yet.
    ///
    /// A failing listener is skipped with a warning: a busy TURN port must not
    /// stop group calls from working, and vice versa.
    pub fn prepare(
        turn: Option<TurnConfig>,
        sfu: Option<(SfuConfig, Arc<dyn RoomAccess>)>,
        outbound: Sender<SfuEvent>,
    ) -> Self {
        Self::prepare_with_turn_tcp(turn, None, sfu, outbound)
    }

    /// Prepare media listeners and an optional raw TCP ingress that bridges to
    /// the embedded TURN UDP socket (for nginx stream TLS termination).
    pub fn prepare_with_turn_tcp(
        turn: Option<TurnConfig>,
        turn_tcp_bind: Option<SocketAddr>,
        sfu: Option<(SfuConfig, Arc<dyn RoomAccess>)>,
        outbound: Sender<SfuEvent>,
    ) -> Self {
        let turn = turn.and_then(|config| match TurnServer::prepare(config) {
            Ok(server) => Some(server),
            Err(error) => {
                warn!("[turn] disabled, cannot bind: {error}");
                None
            }
        });
        let turn_tcp = turn_tcp_bind.and_then(|bind| {
            let Some(turn) = turn.as_ref() else {
                warn!("[turn] TCP ingress disabled because embedded UDP TURN is off");
                return None;
            };
            match turn::TurnTcpServer::prepare(bind, turn.local_addr()) {
                Ok(server) => Some(server),
                Err(error) => {
                    warn!("[turn] TCP ingress disabled, cannot bind: {error}");
                    None
                }
            }
        });
        let sfu = sfu.and_then(|(config, access)| {
            match SfuHandle::prepare(config, access, outbound.clone()) {
                Ok(handle) => Some(handle),
                Err(error) => {
                    warn!("[sfu] disabled, cannot bind: {error}");
                    None
                }
            }
        });
        if let Some(addr) = turn.as_ref().map(TurnServer::local_addr) {
            info!("[turn] STUN/TURN listening on udp://{addr}");
        }
        if let Some(addr) = turn_tcp.as_ref().map(turn::TurnTcpServer::local_addr) {
            info!("[turn] raw TCP ingress listening on {addr} (TLS must terminate upstream)");
        }
        if let Some(addr) = sfu.as_ref().map(SfuHandle::local_addr) {
            info!("[sfu] WebRTC SFU listening on udp://{addr}");
        }
        Self {
            turn,
            turn_tcp,
            sfu,
        }
    }

    /// Start the worker threads. Safe to call once.
    pub fn spawn(&self) {
        if let Some(turn) = self.turn.clone() {
            turn.spawn();
        }
        if let Some(turn_tcp) = self.turn_tcp.clone() {
            turn_tcp.spawn();
        }
        if let Some(sfu) = self.sfu.clone() {
            sfu.spawn();
        }
    }

    pub fn turn_addr(&self) -> Option<SocketAddr> {
        self.turn.as_ref().map(TurnServer::local_addr)
    }

    pub fn sfu_addr(&self) -> Option<SocketAddr> {
        self.sfu.as_ref().map(SfuHandle::local_addr)
    }

    pub fn turn_enabled(&self) -> bool {
        self.turn.is_some()
    }

    pub fn turn_tcp_addr(&self) -> Option<SocketAddr> {
        self.turn_tcp.as_ref().map(turn::TurnTcpServer::local_addr)
    }

    pub fn sfu(&self) -> Option<&SfuHandle> {
        self.sfu.as_ref()
    }

    /// Whether any media listener is alive.
    pub fn is_active(&self) -> bool {
        self.turn.is_some() || self.sfu.is_some()
    }

    /// Public `turn:` URLs for the ICE configuration. When TURN is bound to a
    /// wildcard address the configured `public_ip` (or the bound port on the
    /// relay's public host) is used instead.
    pub fn turn_urls(&self) -> Vec<String> {
        let Some(turn) = self.turn.as_ref() else {
            return Vec::new();
        };
        let addr = turn.local_addr();
        let ip = turn.public_ip().unwrap_or_else(|| addr.ip());
        if ip.is_unspecified() {
            warn!("[turn] no public IP configured; TURN URLs will use {ip}");
        }
        let host = match ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        vec![format!("turn:{host}:{}?transport=udp", addr.port())]
    }
}
