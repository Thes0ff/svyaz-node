//! Operator-configured, memory-only LAN ciphertext relay (stage 1.3).

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::{IntoResponse, Response},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ed25519_dalek::{Signature, VerifyingKey};
use messeger_shared::{LanSession, SendTextRequest};
use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::broadcast;
use tracing::warn;
use uuid::Uuid;

const MAX_FRAME: usize = 256 * 1024;
// In-memory per-subscriber broadcast buffer; bounded worst case is
// `QUEUE_SIZE * MAX_FRAME` (~32 MiB), so slow clients are warned instead of growing memory.
const QUEUE_SIZE: usize = 128;
const AUTH_TIMEOUT: Duration = Duration::from_secs(8);
const PING_EVERY: Duration = Duration::from_secs(25);

type Subscription = (Uuid, broadcast::Sender<String>);
type Clients = Mutex<HashMap<(String, String), Vec<Subscription>>>;
static CLIENTS: OnceLock<Clients> = OnceLock::new();

#[derive(Clone)]
struct AllowUser {
    id: String,
    key: VerifyingKey,
    grant: Option<String>,
}

fn clients() -> &'static Clients {
    CLIENTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn allowlist(raw: &str) -> Option<HashMap<String, AllowUser>> {
    if raw.is_empty() || raw.len() > 64 * 1024 {
        return None;
    }
    let mut users = HashMap::new();
    let mut keys = HashSet::new();
    for entry in raw.split(',') {
        let (id, encoded) = entry.split_once(':')?;
        if id.is_empty()
            || id.len() > 128
            || id.contains('|')
            || id.trim() != id
            || encoded.is_empty()
        {
            return None;
        }
        let bytes = STANDARD.decode(encoded).ok()?;
        let bytes: [u8; 32] = bytes.try_into().ok()?;
        if !keys.insert(bytes) {
            return None;
        }
        let key = VerifyingKey::from_bytes(&bytes).ok()?;
        if key.is_weak() {
            return None;
        }
        if users
            .insert(
                id.to_owned(),
                AllowUser {
                    id: id.to_owned(),
                    key,
                    grant: None,
                },
            )
            .is_some()
        {
            return None;
        }
    }
    Some(users)
}

pub(super) fn available(id: &str, key: &str) -> bool {
    let raw = std::env::var("SVYAZ_LAN_USERS").unwrap_or_default();
    raw.is_empty()
        || allowlist(&raw).is_some_and(|users| {
            !users.contains_key(id)
                && users
                    .values()
                    .all(|u| STANDARD.encode(u.key.as_bytes()) != key)
        })
}

fn active(state: &crate::AppState) -> Option<HashMap<String, AllowUser>> {
    let raw = std::env::var("SVYAZ_LAN_USERS").unwrap_or_default();
    let mut users = if raw.is_empty() {
        HashMap::new()
    } else {
        allowlist(&raw)?
    };
    let mut keys: HashSet<_> = users.values().map(|u| u.key.to_bytes()).collect();
    let db = state.db.conn();
    let mut stmt = db
        .prepare("SELECT user_id,pubkey,id FROM lan_pairs WHERE node=? AND status='approved'")
        .ok()?;
    let rows = stmt
        .query_map([state.node.node_id()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .ok()?;
    for row in rows {
        let (id, encoded, grant) = row.ok()?;
        let Some(key) = public_key(&encoded) else {
            continue;
        };
        if messeger_shared::pairing::valid_user(&id)
            && !users.contains_key(&id)
            && keys.insert(key.to_bytes())
        {
            users.insert(
                id.clone(),
                AllowUser {
                    id,
                    key,
                    grant: Some(grant),
                },
            );
        }
    }
    (!users.is_empty()).then_some(users)
}

pub(super) fn public_key(encoded: &str) -> Option<VerifyingKey> {
    let key = VerifyingKey::from_bytes(&STANDARD.decode(encoded).ok()?.try_into().ok()?).ok()?;
    (!key.is_weak()).then_some(key)
}

pub(super) fn verify(key: &VerifyingKey, payload: &str, encoded: &str) -> bool {
    let Ok(bytes) = STANDARD.decode(encoded) else {
        return false;
    };
    let Ok(sig) = Signature::from_slice(&bytes) else {
        return false;
    };
    key.verify_strict(payload.as_bytes(), &sig).is_ok()
}

fn uuid_v4(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| id.get_version() == Some(uuid::Version::Random))
}

/// Validate the client nonce before creating the challenge or signing `hello`.
fn validated_challenge(nonce: &str) -> Option<String> {
    uuid_v4(nonce).then(|| Uuid::new_v4().to_string())
}

pub(super) async fn ws_upgrade(
    State(state): State<std::sync::Arc<crate::AppState>>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(users) = active(&state) else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    ws.max_message_size(MAX_FRAME)
        .max_frame_size(MAX_FRAME)
        .on_upgrade(move |socket| session(socket, state, users))
}

async fn recv_text(socket: &mut WebSocket) -> Option<String> {
    match socket.recv().await? {
        Ok(Message::Text(text)) if text.len() <= MAX_FRAME => Some(text.to_string()),
        _ => None,
    }
}

async fn session(
    mut socket: WebSocket,
    state: std::sync::Arc<crate::AppState>,
    users: HashMap<String, AllowUser>,
) {
    let Some(nonce) = tokio::time::timeout(AUTH_TIMEOUT, recv_text(&mut socket))
        .await
        .ok()
        .flatten()
    else {
        return;
    };
    let Some(challenge) = validated_challenge(&nonce) else {
        return;
    };
    let node_id = state.node.node_id();
    let hello = LanSession::hello(&node_id, &nonce, &challenge);
    let Ok(hello_frame) = serde_json::to_string(&(challenge.clone(), state.node.sign(&hello)))
    else {
        return;
    };
    if socket
        .send(Message::Text(hello_frame.into()))
        .await
        .is_err()
    {
        return;
    }
    let Some(login) = tokio::time::timeout(AUTH_TIMEOUT, recv_text(&mut socket))
        .await
        .ok()
        .flatten()
    else {
        return;
    };
    let Ok((user_id, signature)): Result<(String, String), _> = serde_json::from_str(&login) else {
        return;
    };
    let Some(user) = users.get(&user_id) else {
        return;
    };
    let scope = LanSession::new(&node_id, &nonce, &challenge, &user_id);
    // Static grants last for the process lifetime. Recheck only the exact
    // dynamic grant: re-pairing the same key cannot revive an old socket.
    let authorized = || {
        user.grant.as_ref().is_none_or(|id| {
            state
                .db
                .conn()
                .query_row(
                    "SELECT 1 FROM lan_pairs WHERE id=? AND status='approved'",
                    [id],
                    |_| Ok(()),
                )
                .is_ok()
        })
    };
    if !verify(&user.key, &scope.login(), &signature) || !authorized() {
        return;
    }

    let (tx, mut rx) = broadcast::channel(QUEUE_SIZE);
    let (mut incoming, mut outgoing) = (0u64, 0u64);
    let subscription_id = Uuid::new_v4();
    if let Ok(mut map) = clients().lock() {
        map.entry((node_id.clone(), user_id.clone()))
            .or_default()
            .push((subscription_id, tx));
    } else {
        return;
    }
    if send_signed(&mut socket, &state, &scope, 0, "ready")
        .await
        .is_err()
    {
        unregister(&node_id, &user_id, subscription_id);
        return;
    }
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut recheck = tokio::time::interval(Duration::from_secs(2));
    ping.tick().await;
    loop {
        tokio::select! {
            _ = recheck.tick() => {if !authorized(){break;}},
            frame = socket.recv() => {
                let Some(Ok(message)) = frame else { break };
                let text = match message {
                    Message::Text(text) => text,
                    Message::Pong(_) => continue,
                    Message::Ping(data) => { if socket.send(Message::Pong(data)).await.is_err() { break; } continue; },
                    _ => break,
                };
                if text.len() > MAX_FRAME || !authorized() { break; }
                let Some(next) = incoming.checked_add(1) else { break };
                let Some((req, request)) = process_send(text.as_str(), user, &scope, next) else { break };
                incoming = next;
                let Ok(payload) = serde_json::to_string(&(&user.id, request)) else { break };
                fanout(&req, &node_id, payload);
            }
            delivered = rx.recv() => {
                if !authorized(){break;}
                let payload = match delivered {
                    Ok(payload) => payload,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!("LAN relay subscriber lagged; skipped {skipped} frame(s)");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let Some(next) = outgoing.checked_add(1) else { break };
                if send_signed(&mut socket, &state, &scope, next, &payload).await.is_err() { break; }
                outgoing = next;
            }
            _ = ping.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() { break; }
            }
        }
    }
    unregister(&node_id, &user_id, subscription_id);
}

fn process_send(
    frame: &str,
    user: &AllowUser,
    scope: &LanSession,
    sequence: u64,
) -> Option<(SendTextRequest, String)> {
    let (request, signature): (String, String) = serde_json::from_str(frame).ok()?;
    if request.len() > MAX_FRAME {
        return None;
    }
    let signed = scope.from_client(sequence, &request);
    if !verify(&user.key, &signed, &signature) {
        return None;
    }
    let req = SendTextRequest::lan_text(&request)?;
    if !req.client_id.as_deref().is_some_and(uuid_v4) {
        return None;
    }
    let envelope = req.envelope.as_ref()?;
    let sized = |s: &str, n: usize| STANDARD.decode(s).is_ok_and(|bytes| bytes.len() == n);
    if !sized(&envelope.ephemeral_public, 32)
        || !sized(&envelope.nonce, 24)
        || STANDARD.decode(&envelope.ciphertext).ok()?.len() <= 16
    {
        return None;
    }
    if envelope.wrapped_keys.iter().any(|key| {
        key.user_id.is_empty()
            || key.user_id.len() > 128
            || !sized(&key.wrapped_key, 48)
            || !sized(&key.key_nonce, 24)
    }) {
        return None;
    }
    Some((req, request))
}

fn fanout(req: &SendTextRequest, node_id: &str, payload: String) {
    let Some(envelope) = &req.envelope else {
        return;
    };
    let Ok(map) = clients().lock() else { return };
    let recipients: HashSet<&str> = envelope
        .wrapped_keys
        .iter()
        .map(|key| key.user_id.as_str())
        .collect();
    for recipient in recipients {
        if let Some(subscribers) = map.get(&(node_id.to_owned(), recipient.to_owned())) {
            for (_, tx) in subscribers {
                let _ = tx.send(payload.clone());
            }
        }
    }
}

async fn send_signed(
    socket: &mut WebSocket,
    state: &crate::AppState,
    scope: &LanSession,
    sequence: u64,
    payload: &str,
) -> Result<(), ()> {
    let signature = state.node.sign(&scope.from_node(sequence, payload));
    let frame = serde_json::to_string(&(payload, signature)).map_err(|_| ())?;
    socket
        .send(Message::Text(frame.into()))
        .await
        .map_err(|_| ())
}

fn unregister(node_id: &str, user_id: &str, subscription_id: Uuid) {
    if let Ok(mut map) = clients().lock() {
        let key = (node_id.to_owned(), user_id.to_owned());
        if let Some(subscribers) = map.get_mut(&key) {
            subscribers.retain(|(id, _)| *id != subscription_id);
            if subscribers.is_empty() {
                map.remove(&key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn allowlist_requires_unique_ids_and_keys_and_valid_base64() {
        let a = SigningKey::from_bytes(&[1; 32]);
        let b = SigningKey::from_bytes(&[2; 32]);
        let enc = |key: &SigningKey| STANDARD.encode(key.verifying_key().to_bytes());
        assert_eq!(
            allowlist(&format!("one:{},two:{}", enc(&a), enc(&b)))
                .unwrap()
                .len(),
            2
        );
        assert!(allowlist(&format!("one:{},one:{}", enc(&a), enc(&b))).is_none());
        assert!(allowlist(&format!("one:{},two:{}", enc(&a), enc(&a))).is_none());
        assert!(allowlist("one:not-base64").is_none());
        assert!(allowlist(&format!("weak:{}", STANDARD.encode([0u8; 32]))).is_none());
    }

    #[test]
    fn root_signature_verification_rejects_tampering() {
        let key = SigningKey::from_bytes(&[3; 32]);
        let message = "svyaz-lan-login-v2|node|nonce|challenge|user";
        let signature = STANDARD.encode(key.sign(message.as_bytes()).to_bytes());
        assert!(verify(&key.verifying_key(), message, &signature));
        assert!(!verify(&key.verifying_key(), "changed", &signature));
        assert!(!verify(&key.verifying_key(), message, "bad"));
    }

    #[test]
    fn only_uuid_v4_nonce_and_client_ids_are_accepted() {
        assert!(uuid_v4("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!uuid_v4("550e8400-e29b-11d4-a716-446655440000"));
        assert!(!uuid_v4("not-a-uuid"));
    }

    #[test]
    fn malformed_nonce_is_rejected_before_challenge_and_signing() {
        assert!(validated_challenge("not-a-uuid").is_none());
        assert!(validated_challenge("550e8400-e29b-41d4-a716-446655440000|injected").is_none());
        assert!(validated_challenge("550e8400-e29b-11d4-a716-446655440000").is_none());
        let challenge = validated_challenge("550e8400-e29b-41d4-a716-446655440000").unwrap();
        assert!(uuid_v4(&challenge));
    }

    #[test]
    fn fanout_reaches_all_devices_but_not_another_node() {
        use messeger_shared::{E2eEnvelope, WrappedKey};
        let node = format!("test-node-{}", Uuid::new_v4());
        let other_node = format!("test-node-{}", Uuid::new_v4());
        let user = format!("test-user-{}", Uuid::new_v4());
        let (first_tx, mut first_rx) = broadcast::channel(2);
        let (second_tx, mut second_rx) = broadcast::channel(2);
        let (foreign_tx, mut foreign_rx) = broadcast::channel(2);
        {
            let mut map = clients().lock().unwrap();
            map.insert(
                (node.clone(), user.clone()),
                vec![(Uuid::new_v4(), first_tx), (Uuid::new_v4(), second_tx)],
            );
            map.insert(
                (other_node.clone(), user.clone()),
                vec![(Uuid::new_v4(), foreign_tx)],
            );
        }
        let req = SendTextRequest {
            client_id: Some(Uuid::new_v4().to_string()),
            chat_id: "chat".into(),
            body: String::new(),
            envelope: Some(E2eEnvelope {
                e2e_version: messeger_shared::E2E_VERSION,
                ephemeral_public: String::new(),
                ciphertext: String::new(),
                nonce: String::new(),
                wrapped_keys: vec![WrappedKey {
                    user_id: user.clone(),
                    device_id: None,
                    wrapped_key: String::new(),
                    key_nonce: String::new(),
                }],
            }),
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        };
        fanout(&req, &node, "payload".into());
        assert_eq!(first_rx.try_recv().unwrap(), "payload");
        assert_eq!(second_rx.try_recv().unwrap(), "payload");
        assert!(foreign_rx.try_recv().is_err());
        let mut map = clients().lock().unwrap();
        map.remove(&(node, user.clone()));
        map.remove(&(other_node, user));
    }
}
