//! Isolated guest access to an already active, locally hosted group-call SFU.
//!
//! Guest-link secrets are stored only as SHA-256 digests. A successful join
//! atomically consumes one use and returns a short-lived EdDSA JWT. Guest
//! sockets are deliberately separate from the authenticated `/ws` session
//! machinery and can only dispatch the four group-call media events.

use std::collections::HashMap;

use axum::{
    body::Body,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, State,
    },
    http::{header, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use messeger_media_sfu::sfu::{SdpKind, SfuCommand};
use messeger_shared::{now_ms, ChatKind, ClientEvent, IceServerConfig, ServerEvent};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::{node, AppState};

const MAX_TTL_MINUTES: i64 = 7 * 24 * 60;
const GUEST_JWT_TTL_SECS: i64 = 60 * 60;
const MAX_USES: i64 = 10_000;
const GUEST_USER_PREFIX: &str = "guest:";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GuestClaims {
    role: String,
    room_id: String,
    call_instance: String,
    guest_id: String,
    exp: i64,
    display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JwtHeader {
    alg: String,
    typ: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateGuestLink {
    ttl_minutes: i64,
    max_uses: Option<i64>,
    label: Option<String>,
}

#[derive(Debug, Serialize)]
struct GuestLinkCreated {
    id: String,
    token: String,
    url: String,
    expires_at: i64,
}

#[derive(Debug, Serialize)]
struct GuestLinkMetadata {
    id: String,
    label: Option<String>,
    use_count: i64,
    max_uses: Option<i64>,
    expires_at: i64,
}

#[derive(Debug, Serialize)]
struct GuestCallInfo {
    node_name: String,
    active: bool,
    guest_calls_enabled: bool,
    room_id: String,
}

#[derive(Debug, Deserialize)]
struct GuestJoinRequest {
    display_name: String,
}

#[derive(Debug, Serialize)]
struct GuestJoinResponse {
    token: String,
    guest_id: String,
    room_id: String,
    exp: i64,
}

#[derive(Debug, Serialize)]
struct IceResponse {
    ice_servers: Vec<IceServerConfig>,
}

#[derive(Debug, Serialize)]
struct ApiFailure {
    code: &'static str,
    message: &'static str,
}

fn failure(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    (status, Json(ApiFailure { code, message })).into_response()
}

fn forbidden() -> Response {
    failure(
        StatusCode::FORBIDDEN,
        "guest_forbidden",
        "guest access is not allowed",
    )
}

fn db_error(error: impl std::fmt::Display) -> Response {
    tracing::error!("guest API database error: {error}");
    failure(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal_error",
        "internal server error",
    )
}

fn active_local_group(state: &AppState, room_id: &str) -> bool {
    if state.db.chat_kind(room_id).ok().flatten() != Some(ChatKind::Group)
        || !matches!(
            state.db.chat_channel_flags(room_id).ok().flatten(),
            Some((false, _, false))
        )
        || state
            .db
            .chat_owner_node(room_id)
            .ok()
            .flatten()
            .is_some_and(|owner| owner != state.node.node_id())
    {
        return false;
    }
    state
        .media
        .as_ref()
        .and_then(|m| m.sfu())
        .and_then(|sfu| sfu.room(room_id))
        .is_some_and(|r| r.is_active())
}

fn guest_instance(state: &AppState, room_id: &str) -> Option<String> {
    state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .and_then(|sfu| sfu.guest_instance(room_id))
}

fn user_and_session(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Option<(messeger_shared::UserDto, String)> {
    super::require_auth(state, headers).ok()
}

fn can_manage_room(state: &AppState, room_id: &str, user: &messeger_shared::UserDto) -> bool {
    user.is_server_admin
        || state
            .media
            .as_ref()
            .and_then(|media| media.sfu())
            .is_some_and(|sfu| {
                sfu.participants(room_id)
                    .iter()
                    .any(|p| p.user_id == user.id)
            })
}

/// Router mounted by the main API router. The bridge should merge/forward these
/// exact paths unchanged; JWT and active-room enforcement happens here too.
pub fn routes() -> Router<std::sync::Arc<AppState>> {
    Router::new()
        .route(
            "/api/calls/{room_id}/guest-links",
            post(create_link).get(list_links),
        )
        .route("/api/calls/{room_id}/guest-links/{id}", delete(revoke_link))
        .route("/api/guest/calls/{token}", get(guest_info))
        .route("/api/guest/calls/{token}/join", post(join_guest))
        .route("/api/guest/rooms/{room_id}/ice", get(guest_ice))
        .route("/ws/guest/{room_id}", get(guest_ws).connect(guest_ws))
}

pub async fn isolate(req: Request<Body>, next: Next) -> Response {
    let path = req.uri().path();
    let guest_bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(is_guest_jwt);
    let guest_ice_path = path.contains("/api/guest/rooms/") && path.ends_with("/ice");
    if guest_bearer && !guest_ice_path {
        return forbidden();
    }
    next.run(req).await
}

fn is_guest_jwt(value: &str) -> bool {
    let mut parts = value.split('.');
    let (Some(_), Some(payload), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    URL_SAFE_NO_PAD
        .decode(payload)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|claims| {
            claims
                .get("role")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        })
        .is_some_and(|role| role == "guest")
}

async fn create_link(
    State(state): State<std::sync::Arc<AppState>>,
    Path(room_id): Path<String>,
    headers: axum::http::HeaderMap,
    Json(req): Json<CreateGuestLink>,
) -> Response {
    let Some((user, _)) = user_and_session(&state, &headers) else {
        return failure(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "authentication required",
        );
    };
    match crate::policies::load(&state.db, &state.config) {
        Ok(policies) if policies.guest_calls_enabled => {}
        Ok(_) => return forbidden(),
        Err(e) => return db_error(e),
    }
    let Some(call_instance) = guest_instance(&state, &room_id) else {
        return forbidden();
    };
    if !active_local_group(&state, &room_id) || !can_manage_room(&state, &room_id, &user) {
        return forbidden();
    }
    if !(1..=MAX_TTL_MINUTES).contains(&req.ttl_minutes)
        || req.max_uses.is_some_and(|n| !(1..=MAX_USES).contains(&n))
    {
        return failure(
            StatusCode::BAD_REQUEST,
            "invalid_guest_link",
            "invalid TTL or use limit",
        );
    }
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if label.is_some_and(|s| s.chars().count() > 80) {
        return failure(
            StatusCode::BAD_REQUEST,
            "invalid_guest_link",
            "label is too long",
        );
    }
    let id = uuid::Uuid::new_v4().to_string();
    let mut raw = [0u8; 32];
    OsRng.fill_bytes(&mut raw);
    let raw_token = URL_SAFE_NO_PAD.encode(raw);
    let digest = hex::encode(Sha256::digest(raw_token.as_bytes()));
    let expires_at = now_ms().saturating_add(req.ttl_minutes.saturating_mul(60_000));
    let db = state.db.conn();
    let result = db.execute(
        "INSERT INTO call_guest_links(id,room_id,call_instance,token_hash,label,created_by,created_at,expires_at,max_uses,use_count,revoked_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,0,NULL)",
        rusqlite::params![id, room_id, call_instance, digest, label, user.id, now_ms(), expires_at, req.max_uses],
    );
    drop(db);
    if let Err(e) = result {
        return db_error(e);
    }
    Json(GuestLinkCreated {
        id,
        token: raw_token.clone(),
        url: format!(
            "{}/join/{raw_token}",
            state.advertised_url().trim_end_matches('/')
        ),
        expires_at,
    })
    .into_response()
}

async fn list_links(
    State(state): State<std::sync::Arc<AppState>>,
    Path(room_id): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some((user, _)) = user_and_session(&state, &headers) else {
        return failure(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "authentication required",
        );
    };
    if !can_manage_room(&state, &room_id, &user) {
        return forbidden();
    }
    let Some(call_instance) = guest_instance(&state, &room_id) else {
        return forbidden();
    };
    let db = state.db.conn();
    let mut stmt = match db.prepare("SELECT id,label,use_count,max_uses,expires_at FROM call_guest_links WHERE room_id=?1 AND call_instance=?2 AND revoked_at IS NULL AND expires_at>?3 AND (max_uses IS NULL OR use_count<max_uses) ORDER BY created_at DESC") { Ok(s) => s, Err(e) => return db_error(e) };
    let rows = stmt.query_map(rusqlite::params![room_id, call_instance, now_ms()], |r| {
        Ok(GuestLinkMetadata {
            id: r.get(0)?,
            label: r.get(1)?,
            use_count: r.get(2)?,
            max_uses: r.get(3)?,
            expires_at: r.get(4)?,
        })
    });
    match rows {
        Ok(rows) => match rows.collect::<Result<Vec<_>, _>>() {
            Ok(rows) => Json(rows).into_response(),
            Err(e) => db_error(e),
        },
        Err(e) => db_error(e),
    }
}

async fn revoke_link(
    State(state): State<std::sync::Arc<AppState>>,
    Path((room_id, id)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some((user, _)) = user_and_session(&state, &headers) else {
        return failure(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "authentication required",
        );
    };
    if !can_manage_room(&state, &room_id, &user) {
        return forbidden();
    }
    let now = now_ms();
    let updated = state.db.conn().execute(
        "UPDATE call_guest_links SET revoked_at=?1 WHERE id=?2 AND room_id=?3 AND revoked_at IS NULL",
        rusqlite::params![now, id, room_id],
    );
    match updated {
        Ok(1) => {}
        Ok(_) => return failure(StatusCode::NOT_FOUND, "not_found", "guest link not found"),
        Err(e) => return db_error(e),
    }
    if let Err(e) = crate::policies::audit(
        &state.db,
        &user.id,
        "guest_link_revoked",
        &format!("{room_id}/{id}"),
    ) {
        return db_error(e);
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn guest_info(
    State(state): State<std::sync::Arc<AppState>>,
    Path(token): Path<String>,
) -> Response {
    let enabled = match crate::policies::load(&state.db, &state.config) {
        Ok(p) => p.guest_calls_enabled,
        Err(e) => return db_error(e),
    };
    let digest = hex::encode(Sha256::digest(token.as_bytes()));
    let found = state.db.conn().query_row("SELECT room_id,call_instance,expires_at,max_uses,use_count,revoked_at FROM call_guest_links WHERE token_hash=?1", [&digest], |r| Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,i64>(2)?,r.get::<_,Option<i64>>(3)?,r.get::<_,i64>(4)?,r.get::<_,Option<i64>>(5)?))).ok();
    let Some((room_id, stored_instance, expires, max, uses, revoked)) = found else {
        return forbidden();
    };
    let active = enabled
        && expires > now_ms()
        && revoked.is_none()
        && max.is_none_or(|m| uses < m)
        && active_local_group(&state, &room_id)
        && stored_instance
            .as_deref()
            .is_some_and(|instance| guest_instance(&state, &room_id).as_deref() == Some(instance));
    Json(GuestCallInfo {
        node_name: state.config.node_name.clone(),
        active,
        guest_calls_enabled: enabled,
        room_id,
    })
    .into_response()
}

async fn join_guest(
    State(state): State<std::sync::Arc<AppState>>,
    Path(token): Path<String>,
    Json(req): Json<GuestJoinRequest>,
) -> Response {
    let display_name = req.display_name.trim();
    if display_name.is_empty()
        || display_name.chars().count() > 48
        || display_name.chars().any(char::is_control)
    {
        return failure(
            StatusCode::BAD_REQUEST,
            "invalid_display_name",
            "invalid guest display name",
        );
    }
    let enabled = match crate::policies::load(&state.db, &state.config) {
        Ok(p) => p.guest_calls_enabled,
        Err(e) => return db_error(e),
    };
    if !enabled {
        return forbidden();
    }
    let digest = hex::encode(Sha256::digest(token.as_bytes()));
    let room = state.db.conn().query_row(
        "SELECT room_id,call_instance FROM call_guest_links WHERE token_hash=?1",
        [&digest],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
    );
    let Ok((room_id, Some(call_instance))) = room else {
        return forbidden();
    };
    if !active_local_group(&state, &room_id)
        || guest_instance(&state, &room_id).as_deref() != Some(call_instance.as_str())
    {
        return forbidden();
    }
    // A single conditional UPDATE serializes concurrent claims: no caller can
    // pass the max-use check without consuming exactly one use.
    let claimed = {
        let db = state.db.conn();
        db.query_row(
            "UPDATE call_guest_links SET use_count=use_count+1 WHERE token_hash=?1 AND call_instance=?2 AND revoked_at IS NULL AND expires_at>?3 AND (max_uses IS NULL OR use_count<max_uses) RETURNING room_id",
            rusqlite::params![digest,call_instance,now_ms()], |r| r.get::<_,String>(0),
        ).ok()
    };
    let Some(room_id) = claimed else {
        return forbidden();
    };
    if !active_local_group(&state, &room_id)
        || guest_instance(&state, &room_id).as_deref() != Some(call_instance.as_str())
    {
        return forbidden();
    }
    let guest_id = uuid::Uuid::new_v4().to_string();
    let exp = now_ms() / 1000 + GUEST_JWT_TTL_SECS;
    let claims = GuestClaims {
        role: "guest".into(),
        room_id: room_id.clone(),
        call_instance,
        guest_id: guest_id.clone(),
        exp,
        display_name: display_name.into(),
    };
    let token = match encode_jwt(&state, &claims) {
        Ok(t) => t,
        Err(e) => return db_error(e),
    };
    Json(GuestJoinResponse {
        token,
        guest_id,
        room_id,
        exp,
    })
    .into_response()
}

fn encode_jwt(state: &AppState, claims: &GuestClaims) -> Result<String, String> {
    let header = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&JwtHeader {
            alg: "EdDSA".into(),
            typ: "JWT".into(),
        })
        .map_err(|e| e.to_string())?,
    );
    let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).map_err(|e| e.to_string())?);
    let input = format!("{header}.{body}");
    Ok(format!("{input}.{}", state.node.sign_url_safe(&input)))
}

fn decode_jwt(state: &AppState, token: &str) -> Option<GuestClaims> {
    let mut parts = token.split('.');
    let (h, p, s) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let header: JwtHeader = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(h).ok()?).ok()?;
    if header.alg != "EdDSA" || header.typ != "JWT" {
        return None;
    }
    let input = format!("{h}.{p}");
    if !node::verify_url_safe_signature(&state.node.public_key_b64(), &input, s) {
        return None;
    }
    let claims: GuestClaims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p).ok()?).ok()?;
    (claims.role == "guest"
        && claims.exp > now_ms() / 1000
        && !claims.room_id.is_empty()
        && !claims.call_instance.is_empty()
        && !claims.guest_id.is_empty())
    .then_some(claims)
}

fn bearer(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn guest_ice(
    State(state): State<std::sync::Arc<AppState>>,
    Path(room_id): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(claims) = bearer(&headers).and_then(|t| decode_jwt(&state, t)) else {
        return forbidden();
    };
    match crate::policies::load(&state.db, &state.config) {
        Ok(policies) if policies.guest_calls_enabled => {}
        Ok(_) => return forbidden(),
        Err(e) => return db_error(e),
    }
    if claims.room_id != room_id
        || !active_local_group(&state, &room_id)
        || guest_instance(&state, &room_id).as_deref() != Some(claims.call_instance.as_str())
    {
        return forbidden();
    }
    let ice_servers = state
        .media
        .as_ref()
        .map(|m| m.call_turn_entries(&format!("guest-room:{room_id}")))
        .unwrap_or_default();
    Json(IceResponse { ice_servers }).into_response()
}

pub(crate) type GuestEventMap = HashMap<String, HashMap<String, mpsc::Sender<ServerEvent>>>;

/// Called from `media::spawn_events` so guest connections receive only room SFU
/// events; no Hub registration or account identity is created.
pub(crate) fn publish_sfu_event(
    media: &crate::media::MediaState,
    event: &messeger_media_sfu::sfu::SfuEvent,
) {
    let (room, target, event) = match event {
        messeger_media_sfu::sfu::SfuEvent::Sdp {
            chat_id,
            session_id,
            kind,
            sdp,
        } if session_id.starts_with(GUEST_USER_PREFIX) => (
            chat_id,
            Some(session_id),
            ServerEvent::GroupCallSdp {
                chat_id: chat_id.clone(),
                sdp: sdp.clone(),
                kind: kind.as_str().into(),
            },
        ),
        messeger_media_sfu::sfu::SfuEvent::Ice {
            chat_id,
            session_id,
            candidate,
        } if session_id.starts_with(GUEST_USER_PREFIX) => (
            chat_id,
            Some(session_id),
            ServerEvent::GroupCallIce {
                chat_id: chat_id.clone(),
                candidate: candidate.clone(),
            },
        ),
        messeger_media_sfu::sfu::SfuEvent::Participants {
            chat_id,
            sessions,
            participants,
        } if sessions.iter().any(|id| id.starts_with(GUEST_USER_PREFIX)) => (
            chat_id,
            None,
            ServerEvent::GroupCallParticipants {
                chat_id: chat_id.clone(),
                participants: participants.clone(),
            },
        ),
        messeger_media_sfu::sfu::SfuEvent::SessionEnded {
            chat_id,
            session_id,
        } if session_id.starts_with(GUEST_USER_PREFIX) => (
            chat_id,
            Some(session_id),
            ServerEvent::GroupCallEnded {
                chat_id: chat_id.clone(),
            },
        ),
        messeger_media_sfu::sfu::SfuEvent::Ended { chat_id, sessions }
            if sessions.iter().any(|id| id.starts_with(GUEST_USER_PREFIX)) =>
        {
            (
                chat_id,
                None,
                ServerEvent::GroupCallEnded {
                    chat_id: chat_id.clone(),
                },
            )
        }
        _ => return,
    };
    if let Ok(mut map) = media.guests.lock() {
        if let Some(listeners) = map.get_mut(room) {
            if let Some(target) = target {
                if listeners
                    .get(target)
                    .is_some_and(|tx| tx.try_send(event).is_err())
                {
                    listeners.remove(target);
                }
            } else {
                listeners.retain(|_, tx| tx.try_send(event.clone()).is_ok());
            }
        }
    }
}

async fn guest_ws(
    State(state): State<std::sync::Arc<AppState>>,
    Path(room_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    match crate::policies::load(&state.db, &state.config) {
        Ok(policies) if policies.guest_calls_enabled => {}
        Ok(_) => return forbidden(),
        Err(e) => return db_error(e),
    }
    if !active_local_group(&state, &room_id) || guest_instance(&state, &room_id).is_none() {
        return forbidden();
    }
    ws.max_message_size(1024 * 1024)
        .on_upgrade(move |socket| guest_socket(state, room_id, socket))
}

async fn guest_socket(state: std::sync::Arc<AppState>, room_id: String, mut socket: WebSocket) {
    let first = tokio::time::timeout(std::time::Duration::from_secs(8), socket.next()).await;
    let Some(Ok(Message::Text(text))) = first.ok().flatten() else {
        let _ = socket.close().await;
        return;
    };
    #[derive(Deserialize)]
    struct First {
        token: String,
    }
    let Some(claims) = serde_json::from_str::<First>(&text)
        .ok()
        .and_then(|f| decode_jwt(&state, &f.token))
    else {
        let _ = socket.close().await;
        return;
    };
    if !matches!(crate::policies::load(&state.db, &state.config), Ok(p) if p.guest_calls_enabled) {
        let _ = socket.close().await;
        return;
    }
    if claims.room_id != room_id
        || !active_local_group(&state, &room_id)
        || guest_instance(&state, &room_id).as_deref() != Some(claims.call_instance.as_str())
    {
        let _ = socket.close().await;
        return;
    }
    let Some(media) = state.media.as_ref() else {
        return;
    };
    let Some(sfu) = media.sfu() else {
        let _ = socket.close().await;
        return;
    };
    // Reusable JWTs may have concurrent sockets. Each gets an independent SFU
    // session so signaling is targeted and disconnects cannot evict each other.
    let session_id = format!(
        "{GUEST_USER_PREFIX}{}:{}",
        claims.guest_id,
        uuid::Uuid::new_v4()
    );
    let (tx, mut rx) = mpsc::channel(64);
    if let Ok(mut events) = media.guests.lock() {
        events
            .entry(room_id.clone())
            .or_default()
            .insert(session_id.clone(), tx);
    }
    let mut joined = false;
    let expiry = tokio::time::sleep(std::time::Duration::from_secs(
        (claims.exp - now_ms() / 1000).max(0) as u64,
    ));
    tokio::pin!(expiry);
    loop {
        tokio::select! {
            _ = &mut expiry => break,
            outgoing_event=rx.recv()=> {
                let Some(event)=outgoing_event else {break};
                if socket.send(Message::Text(serde_json::to_string(&event).unwrap_or_default().into())).await.is_err() || matches!(event,ServerEvent::GroupCallEnded{..}) {break;}
            },
            incoming=socket.next()=> match incoming {
                Some(Ok(Message::Text(text))) => {
                    let Ok(event)=serde_json::from_str::<ClientEvent>(&text) else { let _=send_error(&mut socket,"guest_forbidden").await; break; };
                    let command=match event {
                        ClientEvent::GroupCallJoin{chat_id} if chat_id==room_id && !joined => { joined=true; Some(SfuCommand::Join{chat_id:room_id.clone(),session_id:session_id.clone(),user_id:format!("{GUEST_USER_PREFIX}{}",claims.guest_id),device_id:session_id.clone(),display_name:claims.display_name.clone(),admission:messeger_media_sfu::sfu::Admission::Guest(claims.call_instance.clone())}) },
                        ClientEvent::GroupCallSdp{chat_id,sdp,kind} if chat_id==room_id => SdpKind::parse(&kind).map(|kind|SfuCommand::Sdp{chat_id:room_id.clone(),session_id:session_id.clone(),kind,sdp}),
                        ClientEvent::GroupCallIce{chat_id,candidate} if chat_id==room_id => Some(SfuCommand::Ice{chat_id:room_id.clone(),session_id:session_id.clone(),candidate}),
                        ClientEvent::GroupCallState{chat_id,muted,camera_on,screen_sharing,audio_level} if chat_id==room_id => Some(SfuCommand::State{chat_id:room_id.clone(),session_id:session_id.clone(),muted,camera_on,screen_sharing,audio_level}),
                        ClientEvent::GroupCallLeave{chat_id} if chat_id==room_id => break,
                        _ => { let _=send_error(&mut socket,"guest_forbidden").await; break; }
                    };
                    if let Some(command)=command { let _=sfu.send(command); }
                },
                Some(Ok(Message::Ping(data))) => { if socket.send(Message::Pong(data)).await.is_err(){break;} },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => { let _=send_error(&mut socket,"guest_forbidden").await; break; }
            }
        }
    }
    if joined {
        let _ = sfu.send(SfuCommand::Leave {
            chat_id: room_id.clone(),
            session_id: session_id.clone(),
        });
    }
    if let Ok(mut events) = media.guests.lock() {
        if let Some(listeners) = events.get_mut(&room_id) {
            listeners.remove(&session_id);
            if listeners.is_empty() {
                events.remove(&room_id);
            }
        }
    }
}

async fn send_error(socket: &mut WebSocket, code: &str) -> Result<(), ()> {
    let event = ServerEvent::Error {
        code: code.into(),
        message: "guest access is restricted to this call room".into(),
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&event).map_err(|_| ())?.into(),
        ))
        .await
        .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_hash_is_sha256_and_not_reversible() {
        let value = "opaque guest link token";
        let digest = hex::encode(Sha256::digest(value.as_bytes()));
        assert_eq!(digest.len(), 64);
        assert_ne!(digest, value);
        assert_eq!(digest, hex::encode(Sha256::digest(value.as_bytes())));
    }

    #[test]
    fn guest_identity_is_distinct_from_registered_users() {
        let guest = format!("{GUEST_USER_PREFIX}{}", uuid::Uuid::new_v4());
        assert!(guest.starts_with("guest:"));
        assert!(is_guest_jwt("e30.eyJyb2xlIjoiZ3Vlc3QifQ.sig"));
        assert!(!is_guest_jwt("e30.eyJyb2xlIjoidXNlciJ9.sig"));
        assert!(!is_guest_jwt("bearer-token"));
    }

    #[test]
    fn signing_is_ed25519_jwt_shaped() {
        // Header/claim wire contract: EdDSA JWT, guest role, exp in unix seconds.
        let header = JwtHeader {
            alg: "EdDSA".into(),
            typ: "JWT".into(),
        };
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        let decoded: JwtHeader =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap();
        assert_eq!(decoded.alg, "EdDSA");
        assert_eq!(GUEST_JWT_TTL_SECS, 3600);
    }

    #[test]
    fn link_use_limit_is_claimed_atomically() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE call_guest_links(token_hash TEXT PRIMARY KEY, expires_at INTEGER NOT NULL, max_uses INTEGER, use_count INTEGER NOT NULL, revoked_at INTEGER, room_id TEXT NOT NULL, call_instance TEXT); INSERT INTO call_guest_links VALUES('digest',9999999999999,1,0,NULL,'room','instance-a');",
        ).unwrap();
        let claim = |instance: &str| {
            conn.query_row(
            "UPDATE call_guest_links SET use_count=use_count+1 WHERE token_hash=?1 AND call_instance=?2 AND revoked_at IS NULL AND expires_at>?3 AND (max_uses IS NULL OR use_count<max_uses) RETURNING room_id",
            rusqlite::params!["digest", instance, 1_i64], |r| r.get::<_, String>(0),
        )
        };
        assert!(claim("instance-b").is_err());
        assert_eq!(claim("instance-a").unwrap(), "room");
        assert!(claim("instance-a").is_err());
        let uses: i64 = conn
            .query_row("SELECT use_count FROM call_guest_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uses, 1);
    }
}
