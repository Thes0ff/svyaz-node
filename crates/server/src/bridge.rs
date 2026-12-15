//! Stage 4B. Only the local Svyaz API and its authenticated /ws are reachable.
//! One authenticated WebSocket carries an HTTP/2 session (RFC 8441 for /ws).
mod transport;
use crate::{
    api::{require_server_admin, require_user, ApiError},
    db::Db,
    federation, AppState, ServerConfig,
};
use axum::{
    body::Body,
    extract::{State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
    Json, Router,
};
use messeger_shared::now_ms;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::{watch, Semaphore};
use tokio_util::sync::CancellationToken;
pub(crate) use transport::manage;

const STREAMS: usize = 64;
const MAX_HOMES: usize = 256;
const CLOCK: i64 = 300;
const CONNECT: &str = "/api/bridge/v1/connect";
type Shared = Arc<AppState>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub bridge_enabled: bool,
    pub bridge_mode: String,
    pub bridge_client_enabled: bool,
    pub bridge_upstream_url: Option<String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            bridge_enabled: false,
            bridge_mode: "allowlist".into(),
            bridge_client_enabled: false,
            bridge_upstream_url: None,
        }
    }
}
impl Settings {
    fn validate(&mut self, local: bool) -> anyhow::Result<()> {
        anyhow::ensure!(
            matches!(self.bridge_mode.as_str(), "allowlist" | "open"),
            "invalid bridge mode"
        );
        if let Some(raw) = &self.bridge_upstream_url {
            let url = reqwest::Url::parse(raw.trim())?;
            anyhow::ensure!(
                raw.len() < 2048
                    && (url.scheme() == "https" || local && url.scheme() == "http")
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.path() == "/",
                "invalid bridge URL"
            );
            self.bridge_upstream_url = Some(url.origin().ascii_serialization());
        }
        anyhow::ensure!(
            !self.bridge_client_enabled || self.bridge_upstream_url.is_some(),
            "missing bridge URL"
        );
        Ok(())
    }
}

struct Session {
    tx: hyper::client::conn::http2::SendRequest<Body>,
    stop: CancellationToken,
    slots: Arc<Semaphore>,
    since: i64,
    requests: AtomicU64,
    bytes: Arc<AtomicU64>,
}
#[derive(Default)]
struct Hosts {
    allowed: BTreeMap<String, (String, i64)>,
    online: HashMap<String, Arc<Session>>,
    seen: HashMap<(String, String), i64>,
}
impl Hosts {
    fn permits(&self, cfg: &Settings, id: &str) -> bool {
        cfg.bridge_enabled && (cfg.bridge_mode == "open" || self.allowed.contains_key(id))
    }
    fn revoke(&mut self, cfg: &Settings) {
        self.online.retain(|id, s| {
            let keep =
                cfg.bridge_enabled && (cfg.bridge_mode == "open" || self.allowed.contains_key(id));
            if !keep {
                s.stop.cancel();
            }
            keep
        });
    }
}
pub struct BridgeRegistry {
    settings: watch::Sender<Settings>,
    hosts: Mutex<Hosts>,
    pub(crate) shutdown: CancellationToken,
}
impl BridgeRegistry {
    pub(crate) fn load(db: &Db, config: &ServerConfig) -> anyhow::Result<Self> {
        let mut settings: Settings = db
            .node_setting("bridge")?
            .map(|v| serde_json::from_str(&v))
            .transpose()?
            .unwrap_or_else(|| config.bridge.clone());
        settings.validate(config.federation_allow_private_net)?;
        let allowed = db
            .bridge_nodes()?
            .into_iter()
            .map(|(id, label, t)| (id, (label, t)))
            .collect();
        Ok(Self {
            settings: watch::channel(settings).0,
            hosts: Mutex::new(Hosts {
                allowed,
                ..Default::default()
            }),
            shutdown: CancellationToken::new(),
        })
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Hosts> {
        self.hosts.lock().unwrap_or_else(|e| e.into_inner())
    }
}
impl AppState {
    pub fn advertised_url(&self) -> String {
        let net = self.network.snapshot();
        if !crate::setup::host_is_public(&self.config.public_url) {
            if let Some(url) = net.external_url.or(net.bridge_public_url) {
                return url;
            }
        }
        self.config.public_url.trim_end_matches('/').into()
    }
}
pub(crate) fn routes() -> Router<Shared> {
    Router::new()
        .route(CONNECT, get(connect))
        .route("/bridge/{node_id}", any(transport::proxy))
        .route("/bridge/{node_id}/", any(transport::proxy))
        .route("/bridge/{node_id}/{*rest}", any(transport::proxy))
        .route("/api/admin/bridge/settings", get(settings).patch(update))
        .route(
            "/api/admin/bridge/nodes",
            get(nodes).post(add).delete(remove),
        )
}
fn error(status: StatusCode, code: &'static str) -> ApiError {
    ApiError::new(status, code, code)
}
fn invalid() -> ApiError {
    error(StatusCode::BAD_REQUEST, "invalid_bridge_settings")
}
fn admin(s: &Shared, h: &HeaderMap) -> Result<(), ApiError> {
    require_server_admin(&require_user(s, h)?)
}
async fn settings(State(s): State<Shared>, h: HeaderMap) -> Result<Json<Settings>, ApiError> {
    admin(&s, &h)?;
    Ok(Json(s.bridge.settings.borrow().clone()))
}
async fn update(
    State(s): State<Shared>,
    h: HeaderMap,
    Json(patch): Json<serde_json::Map<String, serde_json::Value>>,
) -> Result<Json<Settings>, ApiError> {
    let actor = require_user(&s, &h)?;
    require_server_admin(&actor)?;
    let mut hosts = s.bridge.lock();
    let prev = s.bridge.settings.borrow().clone();
    let mut value = serde_json::to_value(&prev).map_err(|_| invalid())?;
    value.as_object_mut().ok_or_else(invalid)?.extend(patch);
    let mut cfg: Settings = serde_json::from_value(value).map_err(|_| invalid())?;
    cfg.validate(s.config.federation_allow_private_net)
        .map_err(|_| invalid())?;
    s.db.set_node_setting(
        "bridge",
        &serde_json::to_string(&cfg).map_err(|_| invalid())?,
        now_ms(),
    )?;
    crate::policies::audit(&s.db, &actor.id, "bridge.settings.update", "bridge")?;
    hosts.revoke(&cfg);
    // Host-only edits must not disconnect the node's own upstream.
    s.bridge.settings.send_if_modified(|current| {
        *current = cfg.clone();
        prev.bridge_client_enabled != cfg.bridge_client_enabled
            || prev.bridge_upstream_url != cfg.bridge_upstream_url
    });
    Ok(Json(cfg))
}
#[derive(Deserialize)]
struct Entry {
    node_id: String,
    #[serde(default)]
    label: String,
}
fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id.strip_prefix("svyaz1").is_some_and(|s| {
            s.bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
        })
}
async fn nodes(
    State(s): State<Shared>,
    h: HeaderMap,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    admin(&s, &h)?;
    let hosts = s.bridge.lock();
    let ids = hosts.allowed.keys().chain(
        hosts
            .online
            .keys()
            .filter(|id| !hosts.allowed.contains_key(*id)),
    );
    let rows = ids
        .map(|id| {
            let row = hosts.allowed.get(id);
            let session = hosts.online.get(id);
            serde_json::json!({
                "node_id": id,
                "label": row.map(|r|r.0.as_str()).unwrap_or_default(),
                "created_at": row.map(|r|r.1),
                "status": if session.is_some() {"online"} else {"offline"},
                "connected_at": session.map(|v|v.since),
                "requests": session.map_or(0,|v|v.requests.load(Ordering::Relaxed)),
                "bytes": session.map_or(0,|v|v.bytes.load(Ordering::Relaxed))
            })
        })
        .collect();
    Ok(Json(rows))
}
async fn add(
    State(s): State<Shared>,
    h: HeaderMap,
    Json(row): Json<Entry>,
) -> Result<StatusCode, ApiError> {
    let actor = require_user(&s, &h)?;
    require_server_admin(&actor)?;
    if !valid_id(&row.node_id) || row.label.len() > 256 {
        return Err(invalid());
    }
    let mut hosts = s.bridge.lock();
    let now = now_ms();
    s.db.bridge_allow(&row.node_id, Some(&row.label), now)?;
    crate::policies::audit(&s.db, &actor.id, "bridge.allow", &row.node_id)?;
    hosts
        .allowed
        .entry(row.node_id)
        .or_insert_with(|| (String::new(), now))
        .0 = row.label;
    Ok(StatusCode::NO_CONTENT)
}
async fn remove(
    State(s): State<Shared>,
    h: HeaderMap,
    Json(row): Json<Entry>,
) -> Result<StatusCode, ApiError> {
    let actor = require_user(&s, &h)?;
    require_server_admin(&actor)?;
    let mut hosts = s.bridge.lock();
    s.db.bridge_allow(&row.node_id, None, now_ms())?;
    crate::policies::audit(&s.db, &actor.id, "bridge.disallow", &row.node_id)?;
    hosts.allowed.remove(&row.node_id);
    hosts.revoke(&s.bridge.settings.borrow());
    Ok(StatusCode::NO_CONTENT)
}
fn payload(home: &str, bridge: &str, ts: i64, nonce: &str) -> String {
    format!("svyaz-bridge-connect-v1|{home}|{bridge}|{ts}|{nonce}")
}
async fn connect(
    State(s): State<Shared>,
    h: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let denied = || error(StatusCode::FORBIDDEN, "bridge_not_allowed");
    let header = |name: &str| {
        h.get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    };
    if !s.bridge.settings.borrow().bridge_enabled {
        return Err(error(StatusCode::FORBIDDEN, "bridge_disabled"));
    }
    let id = header("x-svyaz-node-id").to_owned();
    if !s.bridge.lock().permits(&s.bridge.settings.borrow(), &id) {
        return Err(denied());
    }
    let key = header("x-svyaz-public-key");
    let nonce = header("x-svyaz-nonce");
    let ts = header("x-svyaz-timestamp")
        .parse::<i64>()
        .map_err(|_| denied())?;
    let now = now_ms() / 1000;
    if !valid_id(&id)
        || now.abs_diff(ts) > CLOCK as u64
        || nonce.len() != 32
        || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
        || !federation::public_key_matches_node_id(key, &id)
        || !crate::node::verify_signature(
            key,
            &payload(&id, &s.node.node_id(), ts, nonce),
            header("x-svyaz-signature"),
        )
    {
        return Err(denied());
    }
    let mut hosts = s.bridge.lock();
    if !hosts.permits(&s.bridge.settings.borrow(), &id) {
        return Err(denied());
    }
    if hosts.online.len() >= MAX_HOMES && !hosts.online.contains_key(&id) {
        return Err(error(StatusCode::TOO_MANY_REQUESTS, "bridge_full"));
    }
    let ws = ws.map_err(|_| invalid())?;
    hosts.seen.retain(|_, expiry| *expiry >= now);
    let stamp = (id.clone(), nonce.to_owned());
    if hosts.seen.len() >= 16384 || hosts.seen.contains_key(&stamp) {
        return Err(denied());
    }
    hosts.seen.insert(stamp, ts + CLOCK);
    drop(hosts);
    Ok(ws
        .max_message_size(65536)
        .max_frame_size(65536)
        .on_upgrade(move |socket| transport::host(s, id, socket))
        .into_response())
}
