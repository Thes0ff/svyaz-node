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

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use messeger_media_sfu::sfu::{AllowAllAccess, RoomAccess, SfuConfig, SfuEvent, SfuHandle};
use messeger_media_sfu::turn::{rest_credentials, TurnConfig};
use messeger_media_sfu::MediaServer;
use messeger_shared::{IceServerConfig, ServerEvent};
use tokio::sync::mpsc::{channel, Receiver};
use tracing::{info, warn};

use crate::federation::{self, GroupCallIcePayload, GroupCallSdpPayload, GroupCallSnapshotPayload};
use crate::{AppState, ServerConfig};

/// Embedded TURN credentials live for 12 hours. The external coturn contract
/// (`TURN_TTL_SECS`, 1 h) is unchanged.
pub const EMBEDDED_TURN_TTL_SECS: u64 = 43_200;

/// Stage 3B: a federated call gets its own short-lived relay credentials, bound
/// to the call id. This limits new allocations; active ones renew in place
/// until the client releases them or the allocation times out.
pub const CALL_TURN_TTL_SECS: u64 = 12 * 60;

/// Persisted auto-generated TURN shared secret.
const TURN_SECRET_FILE: &str = "turn_secret";

/// Bound media listeners plus everything the API needs to advertise them.
pub struct MediaState {
    pub(crate) guests: Mutex<crate::api::guests::GuestEventMap>,
    pub server: MediaServer,
    /// Shared secret of the embedded TURN relay (generated when unset).
    pub turn_secret: Option<String>,
    pub turn_ttl_secs: u64,
    /// Optional TLS-terminated TURN/TCP endpoint advertised alongside UDP.
    pub turn_tls_host: Option<String>,
    /// Coturn-compatible external TURN shared secret loaded from a protected file.
    pub external_turn_secret: Option<String>,
    external_turn_urls: Vec<String>,
    pub max_participants: usize,
    /// Taken exactly once by [`spawn_events`].
    events_rx: Mutex<Option<Receiver<SfuEvent>>>,
    deliveries: Mutex<HashMap<String, NodeQueue>>,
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
        self.entries_for(user_id, self.turn_ttl_secs)
    }

    /// Ephemeral entries minted for exactly one call. `subject` is
    /// `call:<call_id>`, so two calls never share a relay credential and the
    /// value expires after [`CALL_TURN_TTL_SECS`].
    pub fn call_turn_entries(&self, call_id: &str) -> Vec<IceServerConfig> {
        let subject = format!("call:{call_id}");
        let mut entries = self.entries_for(&subject, CALL_TURN_TTL_SECS);
        if let Some(secret) = self
            .external_turn_secret
            .as_deref()
            .filter(|_| !self.external_turn_urls.is_empty())
        {
            let (username, credential) = rest_credentials(secret, &subject, CALL_TURN_TTL_SECS);
            entries.push(IceServerConfig {
                urls: self.external_turn_urls.clone(),
                username: Some(username),
                credential: Some(credential),
            });
        }
        entries
    }

    fn entries_for(&self, subject: &str, ttl_secs: u64) -> Vec<IceServerConfig> {
        let Some(secret) = self.turn_secret.as_deref() else {
            return Vec::new();
        };
        let mut urls = self.server.turn_urls();
        if self.server.turn_tcp_addr().is_some() {
            add_tls_url(&mut urls, self.turn_tls_host.as_deref());
        }
        if urls.is_empty() {
            return Vec::new();
        }
        let (username, credential) = rest_credentials(secret, subject, ttl_secs);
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
    let turn_tcp_bind = std::env::var("TURN_TCP_BIND").ok().and_then(|raw| {
        if raw.trim().is_empty() {
            return None;
        }
        match parse_addr(raw.trim()) {
            Ok(addr) if addr.ip().is_loopback() => Some(addr),
            Ok(_) => {
                warn!("[turn] TURN_TCP_BIND must be loopback-only behind TLS termination");
                None
            }
            Err(error) => {
                warn!("[turn] invalid TURN_TCP_BIND: {error}");
                None
            }
        }
    });
    let turn_tls_host = std::env::var("TURN_TLS_HOST")
        .ok()
        .map(|host| host.trim().trim_matches(['[', ']']).to_string())
        .filter(|host| !host.is_empty());
    let external_turn_secret = load_external_turn_secret();
    let sfu = sfu_config(config);
    if turn.is_none() && sfu.is_none() && external_turn_secret.is_none() {
        return None;
    }

    let (events_tx, events_rx) = channel(512);
    let access: Arc<dyn RoomAccess> = Arc::new(AllowAllAccess);
    let server = MediaServer::prepare_with_turn_tcp(
        turn,
        turn_tcp_bind,
        sfu.map(|cfg| (cfg, access)),
        events_tx,
    );
    if !server.is_active() && external_turn_secret.is_none() {
        warn!("[media] no UDP media listener could be bound; group calls are off");
        return None;
    }

    Some(Arc::new(MediaState {
        guests: Mutex::default(),
        deliveries: Mutex::default(),
        max_participants: config.sfu_max_participants.max(2),
        turn_ttl_secs: EMBEDDED_TURN_TTL_SECS,
        turn_tls_host,
        external_turn_secret,
        external_turn_urls: config.turn_urls.clone(),
        turn_secret: turn_secret(config),
        server,
        events_rx: Mutex::new(Some(events_rx)),
    }))
}

fn add_tls_url(urls: &mut Vec<String>, host: Option<&str>) {
    if let Some(host) = host.filter(|h| {
        !h.is_empty()
            && h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    }) {
        urls.push(format!("turns:{host}:443?transport=tcp"));
    }
}

fn load_external_turn_secret() -> Option<String> {
    let path = std::env::var("SVYAZ_EXTERNAL_TURN_SECRET_FILE").ok()?;
    let path = Path::new(path.trim());
    if path.as_os_str().is_empty() {
        return None;
    }
    match read_external_secret(path) {
        Ok(raw) if !raw.trim().is_empty() => Some(raw.trim().to_string()),
        Ok(_) => None,
        Err(error) => {
            warn!("[turn] cannot read external TURN secret file: {error}");
            None
        }
    }
}

fn read_external_secret(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o7777 != 0o600 || metadata.nlink() != 1 {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
    }
    if !metadata.is_file() || metadata.len() > 4096 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut text = String::new();
    file.take(4097).read_to_string(&mut text)?;
    if text.len() > 4096 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(text)
}

/// Hand the bound sockets to their worker threads.
pub fn spawn(state: &Arc<AppState>) {
    if let Some(media) = state.media.as_ref() {
        media.server.spawn();
    }
}

/// Forward SFU events to the WebSocket hub. No-op without an SFU.
///
/// Stage 3B: a room may contain participants whose device lives on another
/// node. They occupy the SFU under a synthetic `fed:<node>:<device>` session id,
/// so SDP/ICE addressed to such a session is posted back over S2S instead of
/// the hub, and the owner fans its participant snapshot to every member node.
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
            // Guest sockets are isolated from the account WebSocket hub; copy
            // only SFU media events for rooms in which a guest is connected.
            if let Some(media) = &state.media {
                crate::api::guests::publish_sfu_event(media, &event);
            }
            match event {
                SfuEvent::Sdp {
                    chat_id,
                    session_id,
                    kind,
                    sdp,
                } => {
                    if let Some((node_id, device_id)) =
                        federation::parse_fed_session_id(&session_id)
                    {
                        let node_id = node_id.to_string();
                        let payload = GroupCallSdpPayload {
                            chat_id: chat_id.clone(),
                            owner_node_id: state.node.node_id().to_string(),
                            sender_node_id: state.node.node_id().to_string(),
                            username: username_for_device(&state, &chat_id, device_id),
                            device_id: device_id.to_string(),
                            sdp,
                            kind: kind.as_str().to_string(),
                        };
                        queue_to_member(
                            &state,
                            &node_id,
                            federation::EVENT_GROUP_CALL_SDP,
                            &payload,
                        );
                    } else {
                        state.hub.send_to_session(
                            &session_id,
                            &ServerEvent::GroupCallSdp {
                                chat_id,
                                sdp,
                                kind: kind.as_str().to_string(),
                            },
                        );
                    }
                }
                SfuEvent::Ice {
                    chat_id,
                    session_id,
                    candidate,
                } => {
                    if let Some((node_id, device_id)) =
                        federation::parse_fed_session_id(&session_id)
                    {
                        let node_id = node_id.to_string();
                        let payload = GroupCallIcePayload {
                            chat_id: chat_id.clone(),
                            owner_node_id: state.node.node_id().to_string(),
                            sender_node_id: state.node.node_id().to_string(),
                            username: username_for_device(&state, &chat_id, device_id),
                            device_id: device_id.to_string(),
                            candidate,
                        };
                        queue_to_member(
                            &state,
                            &node_id,
                            federation::EVENT_GROUP_CALL_ICE,
                            &payload,
                        );
                    } else {
                        state.hub.send_to_session(
                            &session_id,
                            &ServerEvent::GroupCallIce { chat_id, candidate },
                        );
                    }
                }
                SfuEvent::Participants {
                    chat_id,
                    sessions,
                    participants,
                } => {
                    let event = ServerEvent::GroupCallParticipants {
                        chat_id: chat_id.clone(),
                        participants: participants.clone(),
                    };
                    let mut nodes: Vec<String> = Vec::new();
                    for session in &sessions {
                        if let Some((node_id, _)) = federation::parse_fed_session_id(session) {
                            if !nodes.iter().any(|known| known == node_id) {
                                nodes.push(node_id.to_string());
                            }
                        } else {
                            state.hub.send_to_session(session, &event);
                        }
                    }
                    for node_id in remote_member_nodes(&state, &chat_id) {
                        if !nodes.contains(&node_id) {
                            nodes.push(node_id);
                        }
                    }
                    for node_id in nodes {
                        let payload = GroupCallSnapshotPayload {
                            chat_id: chat_id.clone(),
                            owner_node_id: state.node.node_id().to_string(),
                            sender_node_id: state.node.node_id().to_string(),
                            participants: participants.clone(),
                            reason: String::new(),
                        };
                        queue_to_member(
                            &state,
                            &node_id,
                            federation::EVENT_GROUP_CALL_STATE,
                            &payload,
                        );
                    }
                }
                SfuEvent::SessionEnded {
                    chat_id,
                    session_id,
                } => {
                    if let Some((node, device)) = federation::parse_fed_session_id(&session_id) {
                        evict_device(
                            &state,
                            &chat_id,
                            node,
                            device,
                            "подключение к звонку завершено",
                        );
                    } else {
                        state
                            .hub
                            .send_to_session(&session_id, &ServerEvent::GroupCallEnded { chat_id });
                    }
                }
                SfuEvent::Ended { chat_id, sessions } => {
                    state.call_keys.end(&chat_id);
                    let event = ServerEvent::GroupCallEnded {
                        chat_id: chat_id.clone(),
                    };
                    let mut nodes: Vec<String> = Vec::new();
                    for session in &sessions {
                        if let Some((node_id, _)) = federation::parse_fed_session_id(session) {
                            if !nodes.iter().any(|known| known == node_id) {
                                nodes.push(node_id.to_string());
                            }
                        } else {
                            state.hub.send_to_session(session, &event);
                        }
                    }
                    for node_id in remote_member_nodes(&state, &chat_id) {
                        if !nodes.contains(&node_id) {
                            nodes.push(node_id);
                        }
                    }
                    for node_id in nodes {
                        let payload = GroupCallSnapshotPayload {
                            chat_id: chat_id.clone(),
                            owner_node_id: state.node.node_id().to_string(),
                            sender_node_id: state.node.node_id().to_string(),
                            participants: Vec::new(),
                            reason: "ended".to_string(),
                        };
                        queue_to_member(
                            &state,
                            &node_id,
                            federation::EVENT_GROUP_CALL_STATE,
                            &payload,
                        );
                    }
                }
            }
        }
        info!("[sfu] event pump stopped");
    });
}

/// Every node that currently has an active member in this chat. The owner
/// fans `group_call.state` to all of them, not only to the nodes that already
/// joined, so a member who has not opened the call still sees the banner.
fn remote_member_nodes(state: &AppState, chat_id: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for member in state.db.chat_member_ids(chat_id).unwrap_or_default() {
        if let Ok(Some(node_id)) = state.db.remote_node_id_for_user(&member) {
            if !out.contains(&node_id) {
                out.push(node_id);
            }
        }
    }
    out
}

/// Username of the participant that owns `device_id` in a room, resolved from
/// the SFU snapshot (the owner node only knows shadow user ids).
fn username_for_device(state: &AppState, chat_id: &str, device_id: &str) -> String {
    let Some(sfu) = state.media.as_ref().and_then(|media| media.sfu()) else {
        return String::new();
    };
    let Some(participant) = sfu
        .participants(chat_id)
        .into_iter()
        .find(|p| p.device_id == device_id)
    else {
        return String::new();
    };
    state
        .db
        .user_by_id(&participant.user_id)
        .ok()
        .flatten()
        .map(|user| user.username)
        .unwrap_or_default()
}

pub(crate) fn evict_device(
    state: &Arc<AppState>,
    chat_id: &str,
    node: &str,
    device: &str,
    reason: &str,
) {
    let Some(remote) = state.federated_calls.take_remote(chat_id, node, device) else {
        return;
    };
    let payload = federation::GroupCallEvictPayload {
        chat_id: chat_id.into(),
        owner_node_id: state.node.node_id().to_string(),
        sender_node_id: state.node.node_id().to_string(),
        username: remote.username,
        device_id: remote.device_id,
        reason: reason.into(),
    };
    queue_to_member(state, node, federation::EVENT_GROUP_CALL_EVICT, &payload);
}

type Delivery = (&'static str, serde_json::Value);

#[derive(Default)]
struct NodeQueue {
    signals: VecDeque<Delivery>,
    snapshots: VecDeque<Delivery>,
}

impl NodeQueue {
    fn push(&mut self, kind: &'static str, payload: serde_json::Value) {
        const LIMIT: usize = 128;
        if kind == federation::EVENT_GROUP_CALL_STATE {
            self.snapshots
                .retain(|(_, old)| old["chat_id"] != payload["chat_id"]);
            if payload["reason"] != "ended" {
                if self.snapshots.len() == LIMIT {
                    self.snapshots.pop_front();
                }
                self.snapshots.push_back((kind, payload));
                return;
            }
        }
        // Room termination is ordered with signalling and cannot be coalesced
        // away by the first snapshot of a new call in the same chat.
        if self.signals.len() == LIMIT {
            self.signals.pop_front();
        }
        self.signals.push_back((kind, payload));
    }

    fn pop(&mut self) -> Option<Delivery> {
        self.signals
            .pop_front()
            .or_else(|| self.snapshots.pop_front())
    }
}

fn queue_to_member<T: serde::Serialize>(
    state: &Arc<AppState>,
    node_id: &str,
    event_type: &'static str,
    payload: &T,
) {
    let Some(media) = &state.media else { return };
    let Ok(value) = serde_json::to_value(payload) else {
        return;
    };
    let mut queues = media.deliveries.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(queue) = queues.get_mut(node_id) {
        queue.push(event_type, value);
        return;
    }
    let node_id = node_id.to_owned();
    queues
        .entry(node_id.clone())
        .or_default()
        .push(event_type, value);
    let state = Arc::clone(state);
    let media = Arc::clone(media);
    // Exactly one worker per busy node. Remove the empty queue under the same
    // lock as enqueue, so no event can be stranded when the worker exits.
    tokio::spawn(async move {
        loop {
            let (kind, payload) = {
                let mut queues = media.deliveries.lock().unwrap_or_else(|e| e.into_inner());
                let Some(next) = queues.get_mut(&node_id).and_then(NodeQueue::pop) else {
                    queues.remove(&node_id);
                    return;
                };
                next
            };
            if let Err(error) = federation::post_call_event(&state, &node_id, kind, &payload).await
            {
                warn!("[sfu] {kind} -> {node_id}: {error}");
            }
        }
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
    // A local-only node (`--bind-host 127.0.0.1`) should not advertise the LAN
    // egress address in ICE candidates: browsers on the same machine can fail
    // to reach it (firewall/VPN). Keep an explicit SFU_BIND_ADDR / SFU_PUBLIC_IP
    // untouched so LAN and public deployments keep their configured address.
    let bind = loopback_default_sfu_bind(config, raw, bind).unwrap_or(bind);
    let mut cfg = SfuConfig::new(bind);
    cfg.public_ip = parse_ip(config.sfu_public_ip.as_deref());
    cfg.max_participants = config.sfu_max_participants.max(2);
    Some(cfg)
}

fn loopback_default_sfu_bind(
    config: &ServerConfig,
    raw_bind: &str,
    bind: SocketAddr,
) -> Option<SocketAddr> {
    if config.sfu_bind_explicit || config.sfu_public_ip.is_some() || !bind.ip().is_unspecified() {
        return None;
    }
    let default_bind = format!("0.0.0.0:{}", messeger_shared::DEFAULT_SFU_PORT);
    if raw_bind != default_bind {
        return None;
    }
    let server_ip = config.bind.trim();
    let loopback = if server_ip.eq_ignore_ascii_case("localhost") {
        Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
    } else {
        server_ip
            .parse::<IpAddr>()
            .ok()
            .filter(|ip| ip.is_loopback())
    }?;
    Some(SocketAddr::new(loopback, bind.port()))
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
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    options
        .open(&path)?
        .write_all(secret.as_bytes())
        .with_context(|| format!("write {}", path.display()))?;
    Ok(secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave3c_node_queue() {
        let mut queue = NodeQueue::default();
        for n in 0..200 {
            queue.push(
                federation::EVENT_GROUP_CALL_STATE,
                serde_json::json!({"chat_id":"a", "n":n}),
            );
        }
        queue.push(federation::EVENT_GROUP_CALL_SDP, serde_json::Value::Null);
        assert_eq!(queue.pop().unwrap().0, federation::EVENT_GROUP_CALL_SDP);
        assert_eq!(queue.pop().unwrap().1["n"], 199);
        assert!(queue.pop().is_none());
        for _ in 0..200 {
            queue.push(federation::EVENT_GROUP_CALL_ICE, serde_json::Value::Null);
        }
        assert_eq!(std::iter::from_fn(|| queue.pop()).count(), 128);
    }

    #[test]
    fn external_secret_requires_a_bounded_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("relay");
        std::fs::write(&path, "test").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(read_external_secret(&path).is_err());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(read_external_secret(&link).is_err());
        }
        assert_eq!(read_external_secret(&path).unwrap(), "test");
        std::fs::write(&path, [0; 4097]).unwrap();
        assert!(read_external_secret(&path).is_err());
    }

    #[test]
    fn tls_follows_udp_and_does_not_expose_loopback_listener() {
        let mut urls = vec!["turn:relay.example:3578?transport=udp".to_string()];
        add_tls_url(&mut urls, Some("relay.example"));
        add_tls_url(&mut urls, Some("bad@relay.example"));
        assert_eq!(
            urls,
            [
                "turn:relay.example:3578?transport=udp",
                "turns:relay.example:443?transport=tcp"
            ]
        );
    }

    #[test]
    fn loopback_api_bind_uses_loopback_default_sfu_candidate() {
        let config = ServerConfig {
            bind: "127.0.0.1".to_string(),
            ..Default::default()
        };
        let sfu = sfu_config(&config).expect("sfu config");
        assert_eq!(
            sfu.bind,
            "127.0.0.1:3579".parse::<SocketAddr>().expect("addr")
        );
        assert!(sfu.public_ip.is_none());
    }

    #[test]
    fn explicit_sfu_public_ip_and_lan_bind_are_preserved() {
        let explicit_ip = ServerConfig {
            bind: "127.0.0.1".to_string(),
            sfu_public_ip: Some("203.0.113.7".to_string()),
            ..Default::default()
        };
        let sfu = sfu_config(&explicit_ip).expect("sfu config");
        assert!(sfu.bind.ip().is_unspecified());
        assert_eq!(sfu.public_ip, Some("203.0.113.7".parse().unwrap()));

        let lan = ServerConfig {
            bind: "192.168.1.5".to_string(),
            ..Default::default()
        };
        let sfu = sfu_config(&lan).expect("sfu config");
        assert!(sfu.bind.ip().is_unspecified());
    }

    #[test]
    fn explicit_custom_sfu_bind_is_preserved_on_loopback_api() {
        let config = ServerConfig {
            bind: "127.0.0.1".to_string(),
            sfu_bind_addr: Some("0.0.0.0:3589".to_string()),
            sfu_bind_explicit: true,
            ..Default::default()
        };
        let sfu = sfu_config(&config).expect("sfu config");
        assert!(sfu.bind.ip().is_unspecified());
        assert_eq!(sfu.bind.port(), 3589);

        // Even the default-looking value is respected when the operator set
        // `SFU_BIND_ADDR` explicitly (e.g. API on loopback behind nginx, LAN SFU).
        let explicit_default = ServerConfig {
            bind: "127.0.0.1".to_string(),
            sfu_bind_explicit: true,
            ..Default::default()
        };
        let sfu = sfu_config(&explicit_default).expect("sfu config");
        assert!(sfu.bind.ip().is_unspecified());
    }
}
