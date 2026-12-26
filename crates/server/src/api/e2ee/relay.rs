//! Signed S2S requests are authenticated by federation_events before dispatch.
//! Only accepted chats participate; discovery / first contact remains separate.
use super::*;
use crate::federation::CryptoRoute;
use messeger_shared::ratchet::DeviceCertificate;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    chat_id: String,
    request: CommitRequest,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    chat_id: String,
    origin: String,
    username: String,
    seq: Option<i64>,
    request: EventRequest,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    chat_id: String,
    username: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    chat_id: String,
    username: String,
    device: String,
    request: ClaimRequest,
}

fn decode<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, ApiError> {
    serde_json::from_value(v.clone()).map_err(|_| ApiError::bad_request("invalid_ratchet_rpc"))
}

fn head(state: &AppState, chat: &str) -> Result<Option<String>, ApiError> {
    state
        .db
        .conn()
        .query_row(
            "SELECT crypto_commit_hash FROM chats WHERE id=?",
            [chat],
            |r| r.get(0),
        )
        .map_err(|_| ApiError::not_found("chat_not_found"))
}

fn accepted(state: &AppState, chat: &str) -> Result<(), ApiError> {
    let members = state.db.chat_member_ids(chat)?;
    for member in &members {
        if state.db.request_state(chat, member)?.as_deref() != Some("none") {
            return Err(ApiError::forbidden("request_pending"));
        }
    }
    if state.db.chat_kind(chat)? == Some(ChatKind::Direct) {
        if members.len() != 2
            || state.db.is_blocked(&members[0], &members[1])?
            || state.db.is_blocked(&members[1], &members[0])?
        {
            return Err(ApiError::not_found("chat_not_found"));
        }
        let a = state
            .db
            .canonical_user_handle(&members[0], &state.node.node_id())?
            .ok_or_else(|| ApiError::not_found("member"))?;
        let b = state
            .db
            .canonical_user_handle(&members[1], &state.node.node_id())?
            .ok_or_else(|| ApiError::not_found("member"))?;
        if federation::federated_chat_id(&a, &b) != chat {
            return Err(ApiError::conflict("noncanonical_chat"));
        }
    }
    Ok(())
}

async fn pinned(
    state: &AppState,
    node: &str,
) -> Result<(crate::db::FederationPeer, E2eeCapabilities), ApiError> {
    let peer = state
        .db
        .federation_peer_by_node_id(node)?
        .ok_or_else(|| ApiError::forbidden("unknown_peer"))?;
    let caps = federation::fetch_e2ee_capabilities(state, &peer)
        .await
        .map_err(federation_api_error)?;
    if !caps.supports_ratchet(true) {
        return Err(ApiError::conflict("fed3_required"));
    }
    Ok((peer, caps))
}

pub(super) async fn route(
    state: &AppState,
    chat: &str,
    require_head: bool,
) -> Result<CryptoRoute, ApiError> {
    let local = state.node.node_id();
    let mut route = CryptoRoute {
        owner: local.clone(),
        local,
        ..Default::default()
    };
    let nodes = group_remote_nodes(state, chat)?;
    if nodes.is_empty() {
        return Ok(route);
    }
    accepted(state, chat)?;
    route.owner = if state.db.chat_kind(chat)? == Some(ChatKind::Direct) {
        route.local.clone().min(nodes[0].clone())
    } else {
        state
            .db
            .chat_owner_node(chat)?
            .ok_or_else(|| ApiError::conflict("missing_owner"))?
    };
    for node in nodes {
        route.peers.push(pinned(state, &node).await?);
    }
    let current = head(state, chat)?;
    for member in state.db.chat_member_ids(chat)? {
        let Some(remote) = state.db.remote_user_row(&member)? else {
            continue;
        };
        let root = remote
            .identity_pubkey
            .ok_or_else(|| ApiError::conflict("missing_remote_identity"))?;
        let (peer, _) = route
            .peers
            .iter()
            .find(|(peer, _)| peer.node_id == remote.node_id)
            .ok_or_else(|| ApiError::conflict("missing_peer"))?;
        let response = federation::ratchet_rpc(
            state,
            peer,
            "e2ee.bundle",
            json!({"chat_id":chat,"username":remote.username}),
        )
        .await
        .map_err(federation_api_error)?;
        if require_head && (current.is_none() || response["head"].as_str() != current.as_deref()) {
            return Err(ApiError::conflict("peer_commit_mismatch"));
        }
        let devices: Vec<DeviceCertificate> = decode(&response["devices"])?;
        if !(1..=256).contains(&devices.len()) {
            return Err(ApiError::conflict("remote_devices_missing"));
        }
        for cert in &devices {
            if cert.address.node_id != remote.node_id
                || messeger_crypto::ratchet::verify_bundle(
                    &root,
                    &KeyBundle {
                        cert: cert.clone(),
                        keys: vec![],
                    },
                    now_ms() as u64,
                )
                .is_err()
            {
                return Err(ApiError::conflict("invalid_remote_device"));
            }
        }
        route.remote.insert(member, devices);
    }
    Ok(route)
}

pub(super) async fn claim_remote(
    state: &AppState,
    chat: &str,
    user: &UserDto,
    device: &str,
    request: &ClaimRequest,
) -> Result<Json<SignedPreKey>, ApiError> {
    require_ratchet_member(state, &user.id, chat)?;
    let route = route(state, chat, true).await?;
    if !route
        .remote
        .values()
        .flatten()
        .any(|c| c.address == request.target)
    {
        return Err(ApiError::not_found("device_bundle_not_found"));
    }
    let (peer, _) = route
        .peers
        .iter()
        .find(|(p, _)| p.node_id == request.target.node_id)
        .ok_or_else(|| ApiError::not_found("unknown_peer"))?;
    let response = federation::ratchet_rpc(
        state,
        peer,
        "e2ee.claim",
        json!({"chat_id":chat,"username":user.username,"device":device,"request":request}),
    )
    .await
    .map_err(federation_api_error)?;
    Ok(Json(decode(&response)?))
}

pub(in crate::api) async fn incoming(
    state: &Arc<AppState>,
    sender: &str,
    envelope: &FederationEventEnvelope,
) -> Result<Json<Value>, ApiError> {
    if !state.config.e2ee_ratchet_enabled {
        return Err(ApiError::not_found("ratchet_disabled"));
    }
    let v = &envelope.payload;
    let chat = v["chat_id"]
        .as_str()
        .ok_or_else(|| ApiError::bad_request("missing_chat"))?;
    if !state.db.node_has_chat_member(chat, sender)? {
        return Err(ApiError::not_found("chat_not_found"));
    }
    accepted(state, chat)?;
    match envelope.event_type.as_str() {
        "e2ee.bundle" => {
            let query: Lookup = decode(v)?;
            let user = state
                .db
                .find_user_by_username(&query.username)?
                .ok_or_else(|| ApiError::not_found("member"))?;
            require_ratchet_member(state, &user.id, &query.chat_id)?;
            let rows = state
                .db
                .active_ratchet_certificates(&user.id, now_ms() as u64)?;
            if rows.len() != state.db.devices_for_user(&user.id)?.len() {
                return Err(ApiError::conflict("incomplete_roster"));
            }
            let devices = rows
                .iter()
                .map(|(_, _, raw, _)| serde_json::from_str::<DeviceCertificate>(raw))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| ApiError::conflict("invalid_cert"))?;
            Ok(Json(json!({"head":head(state,chat)?,"devices":devices})))
        }
        "e2ee.claim" => {
            let q: Claim = decode(v)?;
            let user = state
                .db
                .remote_user_by_handle(sender, &q.username)?
                .ok_or_else(|| ApiError::not_found("member"))?;
            require_ratchet_member(state, &user.user_id, &q.chat_id)?;
            let target = &q.request.target;
            if !target.valid()
                || target.node_id != state.node.node_id()
                || q.request.request_id.is_empty()
                || q.request.request_id.len() > 128
                || q.device.len() > 256
                || q.device.contains('/')
            {
                return Err(ApiError::bad_request("invalid_claim"));
            }
            let now = now_ms();
            let limiter = CLAIM_LIMITER.get_or_init(|| crate::auth::RateLimiter::new(60, 60));
            if let Some(retry) = limiter.hit(&format!("fedclaim:{sender}"), now) {
                return Err(ApiError::rate_limited(retry));
            }
            let route = route(state, chat, true).await?;
            if !route
                .remote
                .get(&user.user_id)
                .is_some_and(|cs| cs.iter().any(|c| c.address.device_id == q.device))
            {
                return Err(ApiError::forbidden("unknown_device"));
            }
            let (owner, _) = state
                .db
                .ratchet_bundle_owner(
                    &target.identity_id,
                    &target.device_id,
                    target.generation,
                    now as u64,
                )?
                .ok_or_else(|| ApiError::not_found("device_bundle_not_found"))?;
            require_ratchet_member(state, &owner, chat)?;
            let (key_id, public, signature, expires_at) = state
                .db
                .claim_ratchet_key(
                    &owner,
                    &target.device_id,
                    target.generation,
                    &format!("{sender}/{}/{}", q.username, q.device),
                    &q.request.request_id,
                    now as u64,
                )
                .map_err(map_catalog_error)?
                .ok_or_else(|| ApiError::not_found("one_time_key_unavailable"))?;
            Ok(Json(json!(SignedPreKey {
                key_id,
                public,
                signature,
                expires_at
            })))
        }
        "e2ee.commit" => {
            let c: Commit = decode(v)?;
            let r = route(state, chat, false).await?;
            apply_commit(state, &c.chat_id, &c.request, &r)
        }
        kind @ ("e2ee.submit" | "e2ee.fanout" | "e2ee.to_device") => {
            let d: Delivery = decode(v)?;
            let mut r = route(state, chat, true).await?;
            let submit = kind == "e2ee.submit";
            if (submit && (r.owner != r.local || d.origin != sender || d.seq.is_some()))
                || (!submit
                    && (r.owner != sender
                        || d.seq.is_none()
                        || envelope.event_id != d.request.event_id
                        || (kind == "e2ee.to_device") != (d.request.class == "room-key")))
            {
                return Err(ApiError::forbidden("invalid_crypto_owner"));
            }
            let user = if d.origin == r.local {
                state
                    .db
                    .find_user_by_username(&d.username)?
                    .filter(|u| u.username == d.username && !u.username.contains('@'))
                    .ok_or_else(|| ApiError::not_found("member"))?
                    .id
            } else {
                state
                    .db
                    .remote_user_by_handle(&d.origin, &d.username)?
                    .ok_or_else(|| ApiError::not_found("member"))?
                    .user_id
            };
            require_ratchet_member(state, &user, chat)?;
            let raw: messeger_shared::ratchet::RatchetEnvelope =
                serde_json::from_str(&d.request.packet)
                    .map_err(|_| ApiError::bad_request("invalid_crypto_packet"))?;
            r.assigned = d.seq;
            r.incoming = Some((sender.into(), kind.into()));
            append(state, d.chat_id, user, raw.sender_device, d.request, &r)
        }
        _ => Err(ApiError::bad_request("unknown_crypto_event")),
    }
}
