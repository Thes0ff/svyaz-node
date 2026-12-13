//! Embedded media services wiring: STUN/TURN relay + WebRTC SFU.
//!
//! [`prepare`] binds the configured UDP listeners during `build_state` (so a
//! `:0` test bind resolves the real port before it is advertised) and stores the
//! outbound [`SfuEvent`] receiver inside [`MediaState`]. [`spawn`] moves the
//! listeners to their blocking threads, and [`spawn_events`] pumps SFU events
//! into the WebSocket hub.
//!
//! Both listeners are optional and independent:
//!
//! * TURN — `TURN_ENABLED` (opt-in) + `TURN_BIND_ADDR` / `TURN_PUBLIC_IP` /
//!   `TURN_REALM` / `TURN_SECRET`.
//! * SFU — `SFU_BIND_ADDR` (empty disables it) / `SFU_PUBLIC_IP` /
//!   `SFU_MAX_PARTICIPANTS`.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use messeger_media_sfu::sfu::{AllowAllAccess, RoomAccess, SfuConfig, SfuEvent, SfuHandle};
use messeger_media_sfu::turn::{rest_credentials, TurnConfig};
use messeger_media_sfu::MediaServer;
use messeger_shared::{IceServerConfig, ServerEvent};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tracing::{info, warn};

use crate::{AppState, ServerConfig};

/// Embedded TURN credentials live for 12 hours. The external coturn contract
/// (`TURN_TTL_SECS`, 1 h) is unchanged.
pub const EMBEDDED_TURN_TTL_SECS: u64 = 43_200;

/// Persisted auto-generated TURN shared secret.
const TURN_SECRET_FILE: &str = "turn_secret";

/// Bound media listeners plus everything the API needs to advertise them.
pub struct MediaState {
    pub server: MediaServer,
    /// Shared secret of the embedded TURN relay (generated when unset).
    pub turn_secret: Option<String>,
    pub turn_ttl_secs: u64,
    pub max_participants: usize,
    /// Taken exactly once by [`spawn_events`].
    events_rx: Mutex<Option<UnboundedReceiver<SfuEvent>>>,
}

impl std::fmt::Debug for MediaState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaState")
            .field("turn", &self.server.turn_addr())
            .field("sfu", &self.server.sfu_addr())
            .finish()
    }
}

impl MediaState {
    pub fn sfu(&self) -> Option<&SfuHandle> {
        self.server.sfu()
    }

    /// ICE entries for the embedded relay, with per-user REST credentials.
    ///
    /// The relay answers STUN Binding on the same UDP socket, so clients get
    /// one plain `stun:` entry plus the authenticated `turn:` entry. Browsers
    /// apply the username/credential only to the `turn:` URL.
    pub fn turn_entries(&self, user_id: &str) -> Vec<IceServerConfig> {
        let Some(secret) = self.turn_secret.as_deref() else {
            return Vec::new();
        };
        let urls = self.server.turn_urls();
        if urls.is_empty() {
            return Vec::new();
        }
        let (username, credential) = rest_credentials(secret, user_id, self.turn_ttl_secs);
        let mut entries = Vec::new();
        // `turn:<host>:<port>?transport=udp` → `stun:<host>:<port>`.
        if let Some(host_port) = urls
            .iter()
            .find_map(|url| url.strip_prefix("turn:"))
            .map(|rest| rest.split('?').next().unwrap_or(rest))
        {
            entries.push(IceServerConfig {
                urls: vec![format!("stun:{host_port}")],
                username: None,
                credential: None,
            });
        }
        entries.push(IceServerConfig {
            urls,
            username: Some(username),
            credential: Some(credential),
        });
        entries
    }

    pub fn turn_enabled(&self) -> bool {
        self.server.turn_enabled() && self.turn_secret.is_some()
    }
}

/// Bind the configured listeners. Never fails: a listener that cannot bind is
/// disabled with a warning so the relay keeps serving everything else.
///
/// Membership and channel-flag checks happen in `api.rs` before queueing
/// `SfuCommand::Join`, so the SFU media thread never touches SQLite.
pub fn prepare(config: &ServerConfig) -> Option<Arc<MediaState>> {
    let turn = turn_config(config);
    let sfu = sfu_config(config);
    if turn.is_none() && sfu.is_none() {
        return None;
    }

    let (events_tx, events_rx) = unbounded_channel();
    let access: Arc<dyn RoomAccess> = Arc::new(AllowAllAccess);
    let server = MediaServer::prepare(turn, sfu.map(|cfg| (cfg, access)), events_tx);
    if !server.is_active() {
        warn!("[media] no UDP media listener could be bound; group calls are off");
        return None;
    }

    Some(Arc::new(MediaState {
        max_participants: config.sfu_max_participants.max(2),
        turn_ttl_secs: EMBEDDED_TURN_TTL_SECS,
        turn_secret: turn_secret(config),
        server,
        events_rx: Mutex::new(Some(events_rx)),
    }))
}

/// Hand the bound sockets to their worker threads.
pub fn spawn(state: &Arc<AppState>) {
    if let Some(media) = state.media.as_ref() {
        media.server.spawn();
    }
}

/// Forward SFU events to the WebSocket hub. No-op without an SFU.
pub fn spawn_events(state: Arc<AppState>) {
    let Some(media) = state.media.as_ref() else {
        return;
    };
    let Some(mut rx) = media
        .events_rx
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
    else {
        return;
    };
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                SfuEvent::Sdp {
                    chat_id,
                    session_id,
                    kind,
                    sdp,
                } => state.hub.send_to_session(
                    &session_id,
                    &ServerEvent::GroupCallSdp {
                        chat_id,
                        sdp,
                        kind: kind.as_str().to_string(),
                    },
                ),
                SfuEvent::Ice {
                    chat_id,
                    session_id,
                    candidate,
                } => state.hub.send_to_session(
                    &session_id,
                    &ServerEvent::GroupCallIce { chat_id, candidate },
                ),
                SfuEvent::Participants {
                    chat_id,
                    sessions,
                    participants,
                } => {
                    let event = ServerEvent::GroupCallParticipants {
                        chat_id,
                        participants,
                    };
                    for session in sessions {
                        state.hub.send_to_session(&session, &event);
                    }
                }
                SfuEvent::Ended { chat_id, sessions } => {
                    let event = ServerEvent::GroupCallEnded { chat_id };
                    for session in sessions {
                        state.hub.send_to_session(&session, &event);
                    }
                }
            }
        }
        info!("[sfu] event pump stopped");
    });
}

fn turn_config(config: &ServerConfig) -> Option<TurnConfig> {
    if !config.turn_enabled {
        return None;
    }
    let bind = match parse_addr(&config.turn_bind_addr) {
        Ok(addr) => addr,
        Err(error) => {
            warn!("[turn] disabled: {error}");
            return None;
        }
    };
    let Some(secret) = turn_secret(config) else {
        warn!("[turn] disabled: no TURN_SECRET configured");
        return None;
    };
    let mut cfg = TurnConfig::new(bind, config.turn_realm.clone(), secret);
    cfg.public_ip = parse_ip(config.turn_public_ip.as_deref());
    cfg.relay_port_min = config.turn_relay_port_min;
    cfg.relay_port_max = config.turn_relay_port_max;
    Some(cfg)
}

fn sfu_config(config: &ServerConfig) -> Option<SfuConfig> {
    let raw = config.sfu_bind_addr.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let bind = match parse_addr(raw) {
        Ok(addr) => addr,
        Err(error) => {
            warn!("[sfu] disabled: {error}");
            return None;
        }
    };
    let mut cfg = SfuConfig::new(bind);
    cfg.public_ip = parse_ip(config.sfu_public_ip.as_deref());
    cfg.max_participants = config.sfu_max_participants.max(2);
    Some(cfg)
}

fn parse_addr(raw: &str) -> Result<SocketAddr> {
    let raw = raw.trim();
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(port) = raw.parse::<u16>() {
        return Ok(SocketAddr::from(([0, 0, 0, 0], port)));
    }
    anyhow::bail!("expected `host:port` or a port, got `{raw}`")
}

fn parse_ip(raw: Option<&str>) -> Option<IpAddr> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    match raw.parse::<IpAddr>() {
        Ok(ip) => Some(ip),
        Err(_) => {
            warn!("[media] ignoring invalid public IP `{raw}`");
            None
        }
    }
}

/// `TURN_SECRET`, or a persisted random secret in `<data_dir>/turn_secret`.
fn turn_secret(config: &ServerConfig) -> Option<String> {
    if let Some(secret) = config.turn_secret_embedded.as_deref() {
        let secret = secret.trim();
        if !secret.is_empty() {
            return Some(secret.to_string());
        }
    }
    if !config.turn_enabled {
        return None;
    }
    match load_or_create_secret(&config.data_dir) {
        Ok(secret) => Some(secret),
        Err(error) => {
            warn!("[turn] cannot persist the relay secret: {error:#}");
            None
        }
    }
}

fn load_or_create_secret(data_dir: &Path) -> Result<String> {
    let path = data_dir.join(TURN_SECRET_FILE);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let raw = raw.trim();
        if !raw.is_empty() {
            return Ok(raw.to_string());
        }
    }
    // 32 random bytes as hex, same strength as `openssl rand -hex 32`.
    let mut bytes = [0u8; 32];
    use rand::RngCore;
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let secret = hex::encode(bytes);
    std::fs::write(&path, secret.as_bytes())
        .with_context(|| format!("write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(secret)
}
