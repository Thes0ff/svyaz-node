use super::*;
mod relay;
use axum::{
    extract::{DefaultBodyLimit, Path, State},
    routing::{get, post, put},
    Json, Router,
};
use messeger_shared::ratchet::{
    ClaimRequest, DeviceAddress, E2eeCapabilities, KeyBundle, SignedPreKey,
};
pub(super) use relay::incoming;

const MAX_OTK_BATCH: usize = 50;
const MAX_BUNDLE_BYTES: usize = 64 * 1024;
const CAPABILITIES_TTL_MS: u64 = 5 * 60 * 1000;
const MAX_CERT_TTL_MS: u64 = 90 * 24 * 60 * 60 * 1000;
const MAX_OTK_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
static CLAIM_LIMITER: std::sync::OnceLock<crate::auth::RateLimiter> = std::sync::OnceLock::new();

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/chats/{chat_id}/crypto-call",
            post(call_keys::exchange).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/api/e2ee/capabilities", get(capabilities))
        .route("/api/e2ee/pool", get(pool))
        .route("/api/e2ee/capabilities/{node_id}", get(peer_capabilities))
        .route(
            "/api/e2ee/bundle",
            put(put_bundle).layer(DefaultBodyLimit::max(MAX_BUNDLE_BYTES)),
        )
        .route(
            "/api/e2ee/bundle/{identity_id}/{device_id}/{generation}",
            get(get_bundle),
        )
        .route(
            "/api/e2ee/claim",
            post(claim).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/api/e2ee/heads", get(heads))
        .route(
            "/api/chats/{chat_id}/crypto-proposal",
            get(proposal).post(vote),
        )
        .route(
            "/api/chats/{chat_id}/crypto-commit",
            get(chain).post(commit_chat),
        )
        .route(
            "/api/chats/{chat_id}/crypto-events",
            get(catch_up).post(submit_event),
        )
}

// First cutover is explicit and unanimous. A vote binds the precise legacy
// boundary and roster. Later messages invalidate all earlier votes.
fn local_proposal(state: &AppState, user: &str, chat: &str) -> Result<serde_json::Value, ApiError> {
    if !state.config.e2ee_ratchet_enabled {
        return Err(ApiError::not_found("ratchet_disabled"));
    }
    require_ratchet_member(state, user, chat)?;
    if !group_remote_nodes(state, chat)?.is_empty() {
        return Err(ApiError::conflict("federated_approval_required"));
    }
    let conn = state.db.conn();
    let (cutover,barrier):(i64,i64)=conn.query_row("SELECT COALESCE((SELECT MAX(seq) FROM messages WHERE chat_id=c.id),0),c.key_epoch FROM chats c WHERE c.id=? AND c.crypto_mode='legacy' AND c.kind IN ('direct','group') AND c.is_official=0 AND c.is_channel=0",[chat],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|ApiError::conflict("transition_unavailable"))?;
    let roster = crate::db::Db::checked_roster(&conn, chat, now_ms() as u64, &Default::default())
        .map_err(map_catalog_error)?;
    if roster.len() < 2 {
        return Err(ApiError::conflict("incomplete_roster"));
    }
    let mut roots = std::collections::BTreeMap::new();
    for (c, _) in &roster {
        let root:String=conn.query_row("SELECT u.identity_pubkey FROM users u JOIN user_devices d ON u.id=d.user_id WHERE d.device_id=?",[&c.address.device_id],|r|r.get(0)).map_err(|_|ApiError::conflict("missing_root"))?;
        roots.insert(c.address.identity_id.clone(), root);
    }
    let hash = messeger_shared::ratchet::commit::roster_hash(&roster);
    Ok(
        serde_json::json!({"chat_id":chat,"roster":roster,"roots":roots,"roster_hash":hash,"epoch":barrier.max(1).saturating_add(cutover),"cutover":cutover,"previous_commit_hash":null}),
    )
}
async fn proposal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (user, _, _) = require_auth_device(&state, &headers)?;
    local_proposal(&state, &user.id, &chat).map(Json)
}
async fn vote(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat): Path<String>,
    Json(value): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (user, _, device) = require_auth_device(&state, &headers)?;
    let p = local_proposal(&state, &user.id, &chat)?;
    let approval: CommitApproval =
        serde_json::from_value(value.clone()).map_err(|_| ApiError::bad_request("approval"))?;
    if approval.device_id != device
        || !state.db.device_belongs_to(&user.id, &device)?
        || approval.signature.len() > 128
    {
        return Err(ApiError::forbidden("wrong_device"));
    }
    let epoch = p["epoch"].as_u64().unwrap();
    let cutover = p["cutover"].as_u64().unwrap();
    let key = format!("{epoch}/{cutover}/{}", p["roster_hash"]);
    let approvals = {
        let conn = state.db.conn();
        conn.execute("INSERT OR REPLACE INTO crypto_approvals(chat,device,proposal,approval) VALUES(?,?,?,?)",rusqlite::params![chat,device,key,value.to_string()]).map_err(crate::db::DbError::from)?;
        let mut stmt = conn
            .prepare(
                "SELECT approval FROM crypto_approvals WHERE chat=? AND proposal=? ORDER BY device",
            )
            .map_err(crate::db::DbError::from)?;
        let rows = stmt
            .query_map(rusqlite::params![chat, key], |r| r.get::<_, String>(0))
            .map_err(crate::db::DbError::from)?;
        let mut votes = Vec::new();
        for row in rows {
            votes.push(
                serde_json::from_str::<serde_json::Value>(&row.map_err(crate::db::DbError::from)?)
                    .map_err(|_| ApiError::conflict("bad_vote"))?,
            );
        }
        votes
    };
    if approvals.len() != p["roster"].as_array().unwrap().len() {
        return Ok(Json(serde_json::json!({"pending":true})));
    }
    let commit_blob=serde_json::json!({"v":1,"chat_id":chat,"epoch":epoch,"cutover":cutover,"previous_commit_hash":null,"roster_hash":p["roster_hash"],"approvals":approvals}).to_string();
    let result = apply_commit(
        &state,
        &chat,
        &CommitRequest {
            epoch,
            cutover,
            commit_blob,
        },
        &Default::default(),
    )?;
    state.hub.broadcast_except(
        &state.db.chat_member_ids(&chat)?,
        None,
        &ServerEvent::RatchetWake,
    );
    Ok(result)
}

async fn heads(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<std::collections::BTreeMap<String, String>>, ApiError> {
    if !state.config.e2ee_ratchet_enabled {
        return Err(ApiError::not_found("ratchet_disabled"));
    }
    let (user, _, _) = require_auth_device(&state, &headers)?;
    let conn = state.db.conn();
    let mut stmt=conn.prepare("SELECT c.id,c.crypto_commit_hash FROM chats c JOIN chat_members m ON c.id=m.chat_id WHERE m.user_id=? AND m.request_state='none' AND c.crypto_mode='ratchet3'").map_err(crate::db::DbError::from)?;
    let rows = stmt
        .query_map([user.id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(crate::db::DbError::from)?;
    Ok(Json(
        rows.collect::<rusqlite::Result<_>>()
            .map_err(crate::db::DbError::from)?,
    ))
}

#[derive(Deserialize)]
struct ChainQuery {
    #[serde(default)]
    after: i64,
}
async fn chain(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat): Path<String>,
    axum::extract::Query(q): axum::extract::Query<ChainQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.config.e2ee_ratchet_enabled {
        return Err(ApiError::not_found("ratchet_disabled"));
    }
    let (user, _, _) = require_auth_device(&state, &headers)?;
    require_ratchet_member(&state, &user.id, &chat)?;
    let conn = state.db.conn();
    let head:Option<String>=conn.query_row("SELECT c.crypto_commit_hash FROM chats c JOIN chat_members m ON m.chat_id=c.id WHERE c.id=? AND m.user_id=? AND m.request_state='none'",rusqlite::params![chat,user.id],|r|r.get(0)).map_err(|_|ApiError::not_found("chat_not_found"))?;
    let mut stmt=conn.prepare("SELECT commit_blob,roster FROM crypto_commits WHERE chat_id=? AND epoch>? ORDER BY epoch LIMIT 16").map_err(crate::db::DbError::from)?;
    let rows = stmt
        .query_map(rusqlite::params![chat, q.after], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .map_err(crate::db::DbError::from)?;
    let mut links = Vec::new();
    for row in rows {
        let (blob, roster) = row.map_err(crate::db::DbError::from)?;
        links.push(serde_json::json!({"blob":blob,"roster":roster}));
    }
    Ok(Json(serde_json::json!({"head":head,"links":links})))
}

async fn pool(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Pool status is part of prekeys1, available before a v3 cutover.
    let (user, _, device_id) = require_auth_device(&state, &headers)?;
    if !state.db.device_belongs_to(&user.id, &device_id)? {
        return Err(ApiError::unauthorized("active_device_required"));
    }
    let available = state.db.ratchet_pool_available(
        &user.id,
        &device_id,
        messeger_shared::now_ms().max(0) as u64,
    )?;
    Ok(Json(serde_json::json!({"available": available})))
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct CommitRequest {
    epoch: u64,
    commit_blob: String,
    cutover: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitApproval {
    node_id: String,
    identity_id: String,
    device_id: String,
    generation: u64,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitBlob {
    v: u32,
    chat_id: String,
    epoch: u64,
    roster_hash: String,
    previous_commit_hash: Option<String>,
    cutover: u64,
    approvals: Vec<CommitApproval>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct EventRequest {
    event_id: String,
    epoch: u64,
    class: String,
    packet: String,
}

#[derive(Deserialize)]
struct CatchUpQuery {
    #[serde(default)]
    after_seq: i64,
    #[serde(default = "default_event_limit")]
    limit: i64,
}

fn default_event_limit() -> i64 {
    100
}

pub(super) fn require_ratchet_member(
    state: &AppState,
    user_id: &str,
    chat_id: &str,
) -> Result<(), ApiError> {
    if state.db.chat_member_role(chat_id, user_id)?.is_some() {
        if state.db.request_state(chat_id, user_id)?.as_deref() != Some("none") {
            return Err(ApiError::forbidden("request_pending"));
        }
        Ok(())
    } else {
        Err(ApiError::not_found("chat_not_found"))
    }
}

async fn commit_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(request): Json<CommitRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.config.e2ee_ratchet_enabled {
        return Err(ApiError::not_found("ratchet_disabled"));
    }
    let (user, _, _) = require_auth_device(&state, &headers)?;
    require_ratchet_member(&state, &user.id, &chat_id)?;
    let route = relay::route(&state, &chat_id, false).await?;
    let ack = apply_commit(&state, &chat_id, &request, &route)?;
    for (peer, _) in &route.peers {
        let response = federation::ratchet_rpc(
            &state,
            peer,
            "e2ee.commit",
            serde_json::json!({"chat_id":chat_id,"request":request}),
        )
        .await
        .map_err(federation_api_error)?;
        if response["commit_hash"] != ack.0["commit_hash"] {
            return Err(ApiError::conflict("peer_commit_mismatch"));
        }
    }
    Ok(ack)
}

fn apply_commit(
    state: &AppState,
    chat_id: &str,
    request: &CommitRequest,
    route: &federation::CryptoRoute,
) -> Result<Json<serde_json::Value>, ApiError> {
    if request.epoch == 0
        || request.epoch > i64::MAX as u64
        || request.cutover > i64::MAX as u64
        || request.commit_blob.is_empty()
        || request.commit_blob.len() > 64 * 1024
    {
        return Err(ApiError::bad_request("invalid_crypto_commit"));
    }
    let commit: CommitBlob = serde_json::from_str(&request.commit_blob)
        .map_err(|_| ApiError::bad_request("invalid_crypto_commit"))?;
    if commit.v != 1
        || commit.chat_id != chat_id
        || commit.epoch != request.epoch
        || commit.cutover != request.cutover
        || commit.approvals.is_empty()
        || commit.approvals.len() > 256
    {
        return Err(ApiError::bad_request("invalid_crypto_commit"));
    }

    let now = messeger_shared::now_ms().max(0) as u64;
    let mut expected = Vec::<(
        DeviceAddress,
        String,
        messeger_shared::ratchet::DeviceCertificate,
        String,
    )>::new();
    for member_id in state.db.chat_member_ids(chat_id)? {
        if let Some(certs) = route.remote.get(&member_id) {
            let role = state
                .db
                .chat_member_role(chat_id, &member_id)?
                .ok_or_else(|| ApiError::conflict("membership_changed"))?;
            for c in certs {
                expected.push((
                    c.address.clone(),
                    c.ed25519.clone(),
                    c.clone(),
                    role.as_str().to_string(),
                ));
            }
            continue;
        }
        let root = state
            .db
            .user_identity(&member_id)?
            .and_then(|row| row.identity_pubkey)
            .ok_or_else(|| ApiError::conflict("device_identity_missing"))?;
        let identity_id = messeger_crypto::identity_id_for_public(&root)
            .ok_or_else(|| ApiError::conflict("device_identity_invalid"))?;
        let certificates = state.db.active_ratchet_certificates(&member_id, now)?;
        let devices = state.db.devices_for_user(&member_id)?;
        if devices.len() != certificates.len() {
            return Err(ApiError::conflict("device_bundle_missing"));
        }
        let role = state
            .db
            .chat_member_role(chat_id, &member_id)?
            .ok_or_else(|| ApiError::not_found("chat_not_found"))?
            .as_str()
            .to_string();
        for (device_id, root_pubkey, cert_json, generation) in certificates {
            if root_pubkey != root {
                return Err(ApiError::conflict("device_identity_changed"));
            }
            let cert: messeger_shared::ratchet::DeviceCertificate =
                serde_json::from_str(&cert_json)
                    .map_err(|_| ApiError::conflict("device_certificate_invalid"))?;
            if cert.address.identity_id != identity_id
                || cert.address.device_id != device_id
                || cert.address.generation != generation
                || messeger_crypto::ratchet::verify_bundle(
                    &root,
                    &KeyBundle {
                        cert: cert.clone(),
                        keys: vec![],
                    },
                    now,
                )
                .is_err()
            {
                return Err(ApiError::conflict("device_certificate_invalid"));
            }
            expected.push((
                cert.address.clone(),
                cert.ed25519.clone(),
                cert,
                role.clone(),
            ));
        }
    }
    let roster = expected
        .iter()
        .map(|(_, _, cert, role)| (cert.clone(), role.clone()))
        .collect::<Vec<_>>();
    if expected.is_empty()
        || commit.roster_hash != messeger_shared::ratchet::commit::roster_hash(&roster)
    {
        return Err(ApiError::conflict("crypto_roster_mismatch"));
    }
    let mut approvals = std::collections::HashSet::new();
    let payload = messeger_shared::ratchet::commit::signing_payload(
        &commit.chat_id,
        &commit.roster_hash,
        commit.previous_commit_hash.as_deref().unwrap_or(""),
        commit.epoch,
        commit.cutover,
    );
    for approval in &commit.approvals {
        let address = DeviceAddress {
            node_id: approval.node_id.clone(),
            identity_id: approval.identity_id.clone(),
            device_id: approval.device_id.clone(),
            generation: approval.generation,
        };
        if !approvals.insert(address.clone()) {
            return Err(ApiError::bad_request("duplicate_commit_approval"));
        }
        let (_, public, _, _) = expected
            .iter()
            .find(|(expected, _, _, _)| expected == &address)
            .ok_or_else(|| ApiError::forbidden("unexpected_commit_approval"))?;
        let public = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, public)
            .or_else(|_| {
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD_NO_PAD, public)
            })
            .map_err(|_| ApiError::conflict("device_key_invalid"))?;
        let public: [u8; 32] = public
            .try_into()
            .map_err(|_| ApiError::conflict("device_key_invalid"))?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(&public)
            .map_err(|_| ApiError::conflict("device_key_invalid"))?;
        let signature = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &approval.signature,
        )
        .or_else(|_| {
            base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD_NO_PAD,
                &approval.signature,
            )
        })
        .map_err(|_| ApiError::bad_request("invalid_commit_signature"))?;
        let signature = ed25519_dalek::Signature::from_slice(&signature)
            .map_err(|_| ApiError::bad_request("invalid_commit_signature"))?;
        key.verify_strict(&payload, &signature)
            .map_err(|_| ApiError::forbidden("invalid_commit_signature"))?;
    }
    if approvals.len() != expected.len() {
        return Err(ApiError::conflict("commit_approval_incomplete"));
    }
    let hash = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        blake3::hash(request.commit_blob.as_bytes()).as_bytes(),
    );
    let created = state
        .db
        .commit_ratchet_mode(
            chat_id,
            request.epoch,
            &request.commit_blob,
            request.cutover,
            &hash,
            now,
            route,
        )
        .map_err(map_catalog_error)?;
    Ok(Json(
        serde_json::json!({"mode":"ratchet3","epoch":request.epoch,"commit_hash":hash,"cutover":request.cutover,"created":created}),
    ))
}

async fn submit_event(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(request): Json<EventRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.config.e2ee_ratchet_enabled {
        return Err(ApiError::not_found("ratchet_disabled"));
    }
    let (user, _, device_id) = require_auth_device(&state, &headers)?;
    require_ratchet_member(&state, &user.id, &chat_id)?;
    let route = relay::route(&state, &chat_id, true).await?;
    if route.owner != route.local {
        let owner = route
            .peers
            .iter()
            .find(|(peer, _)| peer.node_id == route.owner)
            .ok_or_else(|| ApiError::conflict("missing_owner"))?;
        let payload = serde_json::json!({"chat_id":chat_id,"origin":route.local,"username":user.username,"request":request,"seq":null});
        let raw: messeger_shared::ratchet::RatchetEnvelope = serde_json::from_str(&request.packet)
            .map_err(|_| ApiError::bad_request("invalid_crypto_packet"))?;
        if raw.sender_device != device_id || !raw.valid() {
            return Err(ApiError::forbidden("crypto_sender_mismatch"));
        }
        return federation::ratchet_rpc(&state, &owner.0, "e2ee.submit", payload)
            .await
            .map(Json)
            .map_err(federation_api_error);
    }
    append(&state, chat_id, user.id, device_id, request, &route)
}

fn append(
    state: &Arc<AppState>,
    chat_id: String,
    user_id: String,
    device_id: String,
    request: EventRequest,
    route: &federation::CryptoRoute,
) -> Result<Json<serde_json::Value>, ApiError> {
    if request.epoch == 0
        || request.event_id.len() > 128
        || request.class.len() > 32
        || request.packet.len() > messeger_shared::ratchet::MAX_PACKET
        || !matches!(
            request.class.as_str(),
            "chat" | "room-key" | "key-control" | "feedback" | "publish" | "comment"
        )
    {
        return Err(ApiError::bad_request("invalid_crypto_event"));
    }
    let packet = match messeger_shared::ratchet::WireEnvelope::parse(&request.packet) {
        Ok(messeger_shared::ratchet::WireEnvelope::Ratchet(packet))
            if packet.event_id == request.event_id
                && packet.chat_id == chat_id
                && packet.epoch == request.epoch =>
        {
            packet
        }
        _ => return Err(ApiError::bad_request("invalid_crypto_packet")),
    };
    if packet.sender_device != device_id {
        return Err(ApiError::forbidden("crypto_sender_mismatch"));
    }
    let (seq, created) = state
        .db
        .append_crypto_event(
            &chat_id,
            &request.event_id,
            &format!("{user_id}/{device_id}"),
            request.epoch,
            &request.class,
            &request.packet,
            messeger_shared::now_ms().max(0) as u64,
            route,
        )
        .map_err(map_catalog_error)?;
    if created {
        let members = state.db.chat_member_ids(&chat_id)?;
        state
            .hub
            .broadcast_except(&members, None, &ServerEvent::RatchetWake);
        if !matches!(
            request.class.as_str(),
            "room-key" | "key-control" | "feedback"
        ) {
            for member in members.into_iter().filter(|id| id != &user_id) {
                push_web_offline(state, &member, "message", &chat_id);
            }
        }
    }
    Ok(Json(
        serde_json::json!({"seq":seq,"event_id":request.event_id,"created":created}),
    ))
}

async fn catch_up(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    axum::extract::Query(query): axum::extract::Query<CatchUpQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.config.e2ee_ratchet_enabled {
        return Err(ApiError::not_found("ratchet_disabled"));
    }
    let (user, _, _) = require_auth_device(&state, &headers)?;
    require_ratchet_member(&state, &user.id, &chat_id)?;
    if query.after_seq < 0 || !(1..=200).contains(&query.limit) {
        return Err(ApiError::bad_request("invalid_cursor"));
    }
    let rows = state
        .db
        .crypto_events_after(&chat_id, query.after_seq, query.limit + 1)?;
    let has_more = rows.len() as i64 > query.limit;
    let events = rows.into_iter().take(query.limit as usize).map(|(seq,event_id,sender,epoch,class,packet,created_at)| {
        serde_json::json!({"seq":seq,"event_id":event_id,"sender":sender,"epoch":epoch,"class":class,"packet":packet,"created_at":created_at})
    }).collect::<Vec<_>>();
    let next_seq = events
        .last()
        .and_then(|event| event["seq"].as_i64())
        .unwrap_or(query.after_seq);
    Ok(Json(
        serde_json::json!({"events":events,"next_seq":next_seq,"has_more":has_more}),
    ))
}

async fn peer_capabilities(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Result<Json<E2eeCapabilities>, ApiError> {
    let (user, _, _) = require_auth_device(&state, &headers)?;
    let peer = state
        .db
        .federation_peer_by_node_id(&node_id)?
        .ok_or_else(|| ApiError::not_found("unknown_peer"))?;
    let limiter = CLAIM_LIMITER.get_or_init(|| crate::auth::RateLimiter::new(60, 60));
    if let Some(retry) = limiter.hit(&format!("e2ee-peer:{}", user.id), now_ms()) {
        return Err(ApiError::rate_limited(retry));
    }
    federation::fetch_e2ee_capabilities(&state, &peer)
        .await
        .map(Json)
        .map_err(federation_api_error)
}

async fn capabilities(
    State(state): State<Arc<AppState>>,
) -> Result<Json<E2eeCapabilities>, ApiError> {
    let issued_at = messeger_shared::now_ms().max(0) as u64;
    let mut caps = E2eeCapabilities {
        node_id: state.node.node_id(),
        versions: vec![1, 2],
        flags: vec!["prekeys1".into()],
        issued_at,
        expires_at: issued_at.saturating_add(CAPABILITIES_TTL_MS),
        signature: String::new(),
    };
    if state.config.e2ee_ratchet_enabled {
        caps.versions.push(3);
        caps.flags
            .extend(["ratchet3".into(), "events3".into(), "fed3".into()]);
    }
    caps.signature = state.node.sign_bytes(&caps.signing_payload());
    Ok(Json(caps))
}

async fn put_bundle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(ip): Extension<ClientIp>,
    Json(bundle): Json<KeyBundle>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (user, session_id, device_id) = require_auth_device(&state, &headers)?;
    let now = messeger_shared::now_ms().max(0) as u64;
    let limiter = CLAIM_LIMITER.get_or_init(|| crate::auth::RateLimiter::new(60, 60));
    for key in [
        format!("e2ee-put-ip:{}", ip.0),
        format!("e2ee-put-user:{}", user.id),
    ] {
        if let Some(retry) = limiter.hit(&key, now as i64) {
            return Err(ApiError::rate_limited(retry));
        }
    }
    let address = &bundle.cert.address;
    if !address.valid()
        || address.node_id != state.node.node_id()
        || address.device_id != device_id
        || address.generation == 0
    {
        return Err(ApiError::forbidden("device_certificate_address_mismatch"));
    }
    if bundle.keys.len() > MAX_OTK_BATCH {
        return Err(ApiError::bad_request("too_many_one_time_keys"));
    }
    let encoded =
        serde_json::to_vec(&bundle).map_err(|_| ApiError::bad_request("invalid_bundle"))?;
    if encoded.len() > MAX_BUNDLE_BYTES {
        return Err(ApiError::bad_request("bundle_too_large"));
    }
    let expires = bundle.cert.expires_at;
    if expires <= now || expires.saturating_sub(now) > MAX_CERT_TTL_MS {
        return Err(ApiError::bad_request("invalid_certificate_expiry"));
    }
    if bundle.keys.iter().any(|k| {
        k.expires_at <= now
            || k.expires_at > expires
            || k.expires_at.saturating_sub(now) > MAX_OTK_TTL_MS
    }) {
        return Err(ApiError::bad_request("invalid_one_time_key_expiry"));
    }
    let root = state
        .db
        .user_identity(&user.id)?
        .and_then(|identity| identity.identity_pubkey)
        .ok_or_else(|| ApiError::forbidden("identity_root_not_bound"))?;
    let identity_id = messeger_crypto::identity_id_for_public(&root)
        .ok_or_else(|| ApiError::forbidden("identity_root_invalid"))?;
    if address.identity_id != identity_id {
        return Err(ApiError::forbidden("device_certificate_identity_mismatch"));
    }
    messeger_crypto::ratchet::verify_bundle(&root, &bundle, now)
        .map_err(|_| ApiError::bad_request("invalid_device_bundle_signature"))?;
    let cert =
        serde_json::to_string(&bundle.cert).map_err(|_| ApiError::bad_request("invalid_bundle"))?;
    let keys = bundle
        .keys
        .iter()
        .map(|k| {
            (
                k.key_id.clone(),
                k.public.clone(),
                k.signature.clone(),
                k.expires_at,
            )
        })
        .collect::<Vec<_>>();
    state
        .db
        .put_ratchet_bundle(
            crate::db::RatchetUpload {
                user_id: &user.id,
                device_id: &device_id,
                session_id: &session_id,
                root_pubkey: &root,
                generation: address.generation,
                cert: &cert,
                cert_expires_at: expires,
                keys: &keys,
            },
            now,
        )
        .map_err(map_catalog_error)?;
    Ok(Json(
        serde_json::json!({"stored": true, "key_count": keys.len(),"public_keys":bundle.keys.iter().map(|k|&k.public).collect::<Vec<_>>()}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundlePath {
    identity_id: String,
    device_id: String,
    generation: u64,
}

async fn get_bundle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(path): Path<BundlePath>,
) -> Result<Json<KeyBundle>, ApiError> {
    let (caller, _, caller_device) = require_auth_device(&state, &headers)?;
    if !state.db.device_belongs_to(&caller.id, &caller_device)? {
        return Err(ApiError::unauthorized("active_device_required"));
    }
    let now = messeger_shared::now_ms().max(0) as u64;
    let (owner_id, cert) = state
        .db
        .ratchet_bundle_owner(&path.identity_id, &path.device_id, path.generation, now)?
        .ok_or_else(|| ApiError::not_found("device_bundle_not_found"))?;
    ensure_catalog_access(&state, &caller.id, &owner_id)?;
    let cert = serde_json::from_str(&cert)
        .map_err(|_| ApiError::internal("stored device certificate is invalid"))?;
    // OTKs are never exposed by catalog reads; they are issued only through claim.
    Ok(Json(KeyBundle {
        cert,
        keys: Vec::new(),
    }))
}

#[derive(Deserialize)]
struct ClaimScope {
    chat_id: Option<String>,
}

async fn claim(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(ip): Extension<ClientIp>,
    axum::extract::Query(scope): axum::extract::Query<ClaimScope>,
    Json(request): Json<ClaimRequest>,
) -> Result<Json<SignedPreKey>, ApiError> {
    let (user, _session_id, caller_device) = require_auth_device(&state, &headers)?;
    if !state.db.device_belongs_to(&user.id, &caller_device)? {
        return Err(ApiError::unauthorized("active_device_required"));
    }
    let now = messeger_shared::now_ms().max(0) as u64;
    if state.config.e2ee_ratchet_enabled && request.target.node_id != state.node.node_id() {
        return relay::claim_remote(
            &state,
            scope
                .chat_id
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("missing_chat"))?,
            &user,
            &caller_device,
            &request,
        )
        .await;
    }
    if !request.target.valid()
        || request.target.node_id != state.node.node_id()
        || request.target.identity_id.trim().is_empty()
        || request.request_id.trim().is_empty()
        || request.request_id.len() > 128
    {
        return Err(ApiError::bad_request("invalid_claim"));
    }
    let (owner_id, _) = state
        .db
        .ratchet_bundle_owner(
            &request.target.identity_id,
            &request.target.device_id,
            request.target.generation,
            now,
        )?
        .ok_or_else(|| ApiError::not_found("device_bundle_not_found"))?;
    ensure_catalog_access(&state, &user.id, &owner_id)?;
    let claimant = format!("{}/{}", user.id, caller_device);
    let limiter = CLAIM_LIMITER.get_or_init(|| crate::auth::RateLimiter::new(60, 60));
    for key in [
        format!("e2ee-claim-ip:{}", ip.0),
        format!("e2ee-claim-user:{}", user.id),
    ] {
        if let Some(retry) = limiter.hit(&key, now as i64) {
            return Err(ApiError::rate_limited(retry));
        }
    }
    let key = state
        .db
        .claim_ratchet_key(
            &owner_id,
            &request.target.device_id,
            request.target.generation,
            &claimant,
            &request.request_id,
            now,
        )
        .map_err(map_catalog_error)?;
    let Some((key_id, public, signature, expires_at)) = key else {
        return Err(ApiError::not_found("one_time_key_unavailable"));
    };
    Ok(Json(SignedPreKey {
        key_id,
        public,
        expires_at,
        signature,
    }))
}

fn ensure_catalog_access(
    state: &AppState,
    caller_id: &str,
    target_user_id: &str,
) -> Result<(), ApiError> {
    if caller_id == target_user_id
        || state
            .db
            .has_accepted_common_chat(caller_id, target_user_id)?
    {
        Ok(())
    } else {
        Err(ApiError::not_found("device_bundle_not_found"))
    }
}

fn map_catalog_error(error: crate::db::DbError) -> ApiError {
    match error {
        crate::db::DbError::Invalid(ref reason) if reason == "ratchet_claim_limit" => {
            ApiError::rate_limited(60)
        }
        crate::db::DbError::Invalid(ref reason)
            if reason == "ratchet_session_or_identity_changed" =>
        {
            ApiError::unauthorized("session_or_identity_changed")
        }
        crate::db::DbError::Invalid(ref reason) if reason == "ratchet_generation_revoked" => {
            ApiError::forbidden("device_generation_revoked")
        }
        crate::db::DbError::Invalid(reason) => ApiError::conflict(reason),
        other => ApiError::from(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use messeger_shared::ratchet::{DeviceAddress, DeviceCertificate, SignedPreKey};

    #[test]
    fn legacy_ingress_is_still_v2_only() {
        let mut envelope = E2eEnvelope {
            e2e_version: 2,
            ephemeral_public: "p".into(),
            ciphertext: "c".into(),
            nonce: "n".into(),
            wrapped_keys: vec![messeger_shared::WrappedKey {
                user_id: "u".into(),
                device_id: Some("d".into()),
                wrapped_key: "w".into(),
                key_nonce: "n".into(),
            }],
        };
        assert!(crate::db::validate_e2e_envelope(&envelope).is_ok());
        for version in [1, 3] {
            envelope.e2e_version = version;
            assert!(crate::db::validate_e2e_envelope(&envelope).is_err());
        }
    }

    #[test]
    fn published_capability_contract_is_narrow_and_short_lived() {
        let now = 1_000_000;
        let mut caps = E2eeCapabilities {
            node_id: "svyaz1test".into(),
            versions: vec![1, 2],
            flags: vec!["prekeys1".into()],
            issued_at: now,
            expires_at: now + CAPABILITIES_TTL_MS,
            signature: String::new(),
        };
        assert!(caps.fresh_for("svyaz1test", now));
        caps.flags.push("ratchet3".into());
        assert!(caps.fresh_for("svyaz1test", now));
        caps.expires_at = now + CAPABILITIES_TTL_MS + 1;
        assert!(!caps.fresh_for("svyaz1test", now));
    }

    #[tokio::test]
    async fn real_api_put_get_claim_replay_and_strict_escrow_guard() {
        use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
        let dir = tempfile::tempdir().unwrap();
        let config = crate::api::default_test_config(dir.path());
        let (addr, server, state) = crate::spawn_test_server_with_state(config).await.unwrap();
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");
        let response = client
            .post(format!("{base}/api/auth/register"))
            .json(&serde_json::json!({
                "username":"ratchetapi", "password":"test-password-123",
                "device_id":"ratchet-device", "device_name":"test"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let login: serde_json::Value = response.json().await.unwrap();
        let token = login["token"].as_str().unwrap();
        let user_id = login["user"]["id"].as_str().unwrap();
        let device_id = login["device_id"].as_str().unwrap();

        let root = SigningKey::from_bytes(&[0x11; 32]);
        let root_public = STANDARD.encode(root.verifying_key().to_bytes());
        state.db.bind_user_identity(user_id, &root_public).unwrap();
        let device = SigningKey::from_bytes(&[0x22; 32]);
        let node_id = state.node.node_id();
        let identity_id = messeger_crypto::identity_id_for_public(&root_public).unwrap();
        let now = messeger_shared::now_ms().max(0) as u64;
        let mut cert = DeviceCertificate {
            address: DeviceAddress {
                node_id,
                identity_id: identity_id.clone(),
                device_id: device_id.into(),
                generation: 1,
            },
            curve25519: STANDARD_NO_PAD.encode([0x33; 32]),
            ed25519: STANDARD_NO_PAD.encode(device.verifying_key().to_bytes()),
            capabilities: vec!["prekeys1".into()],
            expires_at: now + 60 * 60 * 1000,
            signature: String::new(),
        };
        cert.signature = STANDARD.encode(root.sign(&cert.signing_payload()).to_bytes());
        let mut prekey = SignedPreKey {
            key_id: "otk-api-1".into(),
            public: STANDARD_NO_PAD.encode([0x44; 32]),
            expires_at: now + 60 * 60 * 1000,
            signature: String::new(),
        };
        prekey.signature =
            STANDARD_NO_PAD.encode(device.sign(&prekey.signing_payload(&cert)).to_bytes());
        let bundle = KeyBundle {
            cert,
            keys: vec![prekey],
        };
        let auth = format!("Bearer {token}");
        let unknown_peer = client
            .get(format!("{base}/api/e2ee/capabilities/unknown"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await
            .unwrap();
        assert_eq!(unknown_peer.status(), reqwest::StatusCode::NOT_FOUND);

        let caps: E2eeCapabilities = client
            .get(format!("{base}/api/e2ee/capabilities"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(caps.versions, vec![1, 2]);
        assert_eq!(caps.flags, vec!["prekeys1"]);
        assert!(messeger_crypto::ratchet::verify_capabilities(
            &state.node.public_key_b64(),
            &state.node.node_id(),
            &caps,
            messeger_shared::now_ms().max(0) as u64,
        ));

        let put = || async {
            client
                .put(format!("{base}/api/e2ee/bundle"))
                .header(reqwest::header::AUTHORIZATION, &auth)
                .json(&bundle)
                .send()
                .await
                .unwrap()
        };
        assert_eq!(put().await.status(), reqwest::StatusCode::OK);
        assert_eq!(put().await.status(), reqwest::StatusCode::OK);
        let pool: serde_json::Value = client
            .get(format!("{base}/api/e2ee/pool"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pool["available"], 1);
        let get: KeyBundle = client
            .get(format!(
                "{base}/api/e2ee/bundle/{identity_id}/{device_id}/1"
            ))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(get.keys.is_empty(), "GET must never expose one-time keys");
        let unauthenticated = client
            .get(format!(
                "{base}/api/e2ee/bundle/{identity_id}/{device_id}/1"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), reqwest::StatusCode::UNAUTHORIZED);

        let outsider_response = client
            .post(format!("{base}/api/auth/register"))
            .json(&serde_json::json!({
                "username":"ratchetoutsider", "password":"test-password-123",
                "device_id":"outsider-device", "device_name":"test"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(outsider_response.status(), reqwest::StatusCode::OK);
        let outsider: serde_json::Value = outsider_response.json().await.unwrap();
        let outsider_auth = format!("Bearer {}", outsider["token"].as_str().unwrap());
        let hidden_bundle = client
            .get(format!(
                "{base}/api/e2ee/bundle/{identity_id}/{device_id}/1"
            ))
            .header(reqwest::header::AUTHORIZATION, &outsider_auth)
            .send()
            .await
            .unwrap();
        assert_eq!(hidden_bundle.status(), reqwest::StatusCode::NOT_FOUND);

        let claim_request = ClaimRequest {
            target: bundle.cert.address.clone(),
            request_id: "request-api-1".into(),
        };
        let claim = || async {
            client
                .post(format!("{base}/api/e2ee/claim"))
                .header(reqwest::header::AUTHORIZATION, &auth)
                .json(&claim_request)
                .send()
                .await
                .unwrap()
        };
        let first: SignedPreKey = claim()
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let replay: SignedPreKey = claim()
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(first, replay);
        assert_eq!(first.key_id, "otk-api-1");
        let pool: serde_json::Value = client
            .get(format!("{base}/api/e2ee/pool"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pool["available"], 0);
        let empty = client
            .post(format!("{base}/api/e2ee/claim"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .json(&ClaimRequest {
                request_id: "request-api-2".into(),
                ..claim_request
            })
            .send()
            .await
            .unwrap();
        assert_eq!(empty.status(), reqwest::StatusCode::NOT_FOUND);
        let hidden_claim = client
            .post(format!("{base}/api/e2ee/claim"))
            .header(reqwest::header::AUTHORIZATION, &outsider_auth)
            .json(&ClaimRequest {
                target: bundle.cert.address.clone(),
                request_id: "outsider".into(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(hidden_claim.status(), reqwest::StatusCode::NOT_FOUND);

        state
            .db
            .set_backup_mode(user_id, RecoveryMode::Strict)
            .unwrap();
        let escrow = client
            .put(format!("{base}/api/account/identity-backup"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .json(&serde_json::json!({"device_id":"legacy", "identity_secret":STANDARD.encode([1u8;32])}))
            .send().await.unwrap();
        assert_eq!(escrow.status(), reqwest::StatusCode::FORBIDDEN);
        let hidden_escrow: serde_json::Value = client
            .get(format!("{base}/api/account/identity-backup"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(hidden_escrow.is_null());
        server.abort();
    }
}
